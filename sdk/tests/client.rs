use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    thread,
    time::Duration,
};
use unibraid_sdk::Client;

#[tokio::test]
async fn reads_v1_and_rejects_redirects() {
    assert!(Client::new("192.0.2.1:7747".parse().unwrap()).is_err());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let client = Client::new(addr).unwrap();
    assert!(client.events(0).await.is_err());
    assert!(client.events(257).await.is_err());
    let server = thread::spawn(move || {
        for (resource, body) in [
            (
                "status",
                r#"{"overlay_ip":"10.173.0.1","devices":1,"reachable":1,"future":true}"#,
            ),
            ("devices", r#"[{"overlay_ip":"10.173.0.2","paths":[]}]"#),
            (
                "channels",
                r#"[{"driver":"direct","online":true,"state":"running"}]"#,
            ),
            (
                "events?limit=4",
                r#"[{"timestamp_ms":1,"overlay_ip":null,"from":null,"to":"direct","reason":"link_available","route_gap_ms":null}]"#,
            ),
            ("status", ""),
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut lines = BufReader::new(&stream).lines();
            assert_eq!(
                lines.next().unwrap().unwrap(),
                format!("GET /api/v1/{resource} HTTP/1.1")
            );
            while !lines.next().unwrap().unwrap().is_empty() {}
            let code = if body.is_empty() {
                "302 Found\r\nLocation: /api/config"
            } else {
                "200 OK"
            };
            write!(
                stream,
                "HTTP/1.1 {code}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    assert_eq!(client.status().await.unwrap().reachable, 1);
    assert_eq!(
        client.devices().await.unwrap()[0].overlay_ip.to_string(),
        "10.173.0.2"
    );
    assert!(client.channels().await.unwrap()[0].online);
    assert_eq!(
        client.events(4).await.unwrap()[0].to.as_deref(),
        Some("direct")
    );
    assert!(client
        .status()
        .await
        .unwrap_err()
        .to_string()
        .contains("302"));
    server.join().unwrap();
}
