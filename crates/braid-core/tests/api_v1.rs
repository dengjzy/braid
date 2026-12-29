#[path = "common/http.rs"]
mod http;
use braid_core::{
    api_v1::{Client, Server},
    config::BraidConfig,
    engine::{BraidEngine, EngineOptions},
    identity::Identity,
    tun::{ChannelPacketDevice, ChannelPacketPort},
};
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::{sleep, timeout},
};

async fn node(id: u8, peer: u8, addr: Option<SocketAddr>) -> (BraidEngine, ChannelPacketPort) {
    let endpoint = addr
        .map(|a| format!("    static_direct: ['{a}']"))
        .unwrap_or_default();
    let config = BraidConfig::from_yaml(&format!(
        r#"node: private{id}
update: {{enabled: false}}
overlay: {{cidr: 10.173.0.0/16, ip: 10.173.0.{id}}}
drivers:
  direct: {{enabled: true, listen: "127.0.0.1:0", stun_enabled: false}}
peers:
  private{peer}:
    ip: 10.173.0.{peer}
    note: hidden-note
    pubkey: "{}"
{endpoint}
"#,
        Identity::from_seed([peer; 32]).public_key_string()
    ))
    .unwrap();
    let (device, port) = ChannelPacketDevice::new(config.overlay.mtu, 16);
    let engine = BraidEngine::start(
        config,
        Identity::from_seed([id; 32]),
        Arc::new(device),
        EngineOptions::default(),
    )
    .await
    .unwrap();
    (engine, port)
}

#[tokio::test]
async fn typed_snapshots_and_events_disclose_only_overlay_data() {
    let (first, _one) = node(1, 2, None).await;
    let (second, _two) = node(2, 1, first.direct_addr()).await;
    let server = Server::start("127.0.0.1:0".parse().unwrap(), second.handle())
        .await
        .unwrap();
    let client = Client::new(server.addr()).unwrap();
    let events = timeout(Duration::from_secs(10), async {
        loop {
            let events = client.events(1).await.unwrap();
            if !events.is_empty() {
                break events;
            }
            sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(events[0].to.as_deref(), Some("direct"));
    assert_eq!(events[0].overlay_ip.unwrap().to_string(), "10.173.0.1");
    let status = client.status().await.unwrap();
    assert_eq!((status.devices, status.reachable), (1, 1));
    assert_eq!(status.overlay_ip.to_string(), "10.173.0.2");
    let devices = client.devices().await.unwrap();
    assert!(devices[0].paths.iter().any(|path| path.primary
        && path.state == "up"
        && path.channel.as_deref() == Some("direct")));
    assert!(client
        .channels()
        .await
        .unwrap()
        .iter()
        .any(|c| c.driver == "direct"));
    for resource in ["status", "devices", "channels", "events"] {
        let res = http::request(server.addr(), "GET", &format!("/api/v1/{resource}"), None).await;
        assert_eq!(res.status, 200);
        assert_eq!(res.header("cache-control"), Some("no-store"));
        assert!(res.header("access-control-allow-origin").is_none());
        assert!(res.json().is_object() || res.json().is_array());
        for private in [
            "127.0.0.1",
            "private",
            "hidden-note",
            "session_ids",
            "pubkey",
            "direct/",
            &Identity::from_seed([1; 32]).public_key_string(),
        ] {
            assert!(!res.body.contains(private));
        }
    }
    drop(server);
    second.shutdown().await.unwrap();
    first.shutdown().await.unwrap();
}

#[tokio::test]
async fn rejects_controls_external_addresses_and_cross_origin_requests() {
    let (engine, _port) = node(1, 2, None).await;
    for addr in ["0.0.0.0:0", "[::]:0", "192.0.2.1:7747"] {
        let addr = addr.parse().unwrap();
        assert!(Client::new(addr).is_err());
        assert!(Server::start(addr, engine.handle()).await.is_err());
    }
    let server = Server::start("127.0.0.1:0".parse().unwrap(), engine.handle())
        .await
        .unwrap();
    let addr = server.addr();
    for path in [
        "/",
        "/api/status",
        "/api/config",
        "/api/v1/config",
        "/api/v2/status",
    ] {
        assert_eq!(http::request(addr, "GET", path, None).await.status, 404);
    }
    for path in ["/api/restart", "/api/join", "/api/v1/devices"] {
        let res = http::request(addr, "POST", path, None).await;
        assert_eq!(res.status, 405);
        assert_eq!(res.header("allow"), Some("GET"));
    }
    for query in ["limit=0", "limit=257", "limit=1&limit=2", "key=1"] {
        assert_eq!(
            http::request(addr, "GET", &format!("/api/v1/events?{query}"), None)
                .await
                .status,
            400
        );
    }
    for headers in [
        "",
        "Host: example.org",
        "Host: localhost\r\nHost: example.org",
        "Host: localhost\r\nOrigin: http://example.org",
        "Host: localhost\r\nOrigin: https://localhost",
        "Host: localhost\r\nSec-Fetch-Site: cross-site",
        "Host: localhost\r\nOrigin: http://localhost\r\nOrigin: null",
    ] {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(format!("GET /api/v1/status HTTP/1.1\r\n{headers}\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).await.unwrap();
        assert!(reply.starts_with("HTTP/1.1 400"));
    }
    drop(server);
    engine.shutdown().await.unwrap();
}
