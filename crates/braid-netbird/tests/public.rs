use anyhow::{ensure, Result};
use braid_netbird::Engine;
use braid_proto::rpc::{PathKind, StartParams};
use std::{path::Path, time::Duration};
use tokio::time::{sleep, timeout};

#[tokio::test]
#[ignore = "public NetBird management TLS and key retrieval"]
async fn public_management() -> Result<()> {
    use tonic::{
        client::Grpc,
        transport::{ClientTlsConfig, Endpoint},
    };
    #[derive(Clone, prost::Message)]
    struct Empty {}
    #[derive(Clone, prost::Message)]
    struct Key {
        #[prost(string, tag = "1")]
        value: String,
    }
    let channel = Endpoint::from_static("https://api.netbird.io:443")
        .tls_config(ClientTlsConfig::new().with_webpki_roots())?
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(10))
        .connect()
        .await?;
    let mut client = Grpc::new(channel);
    client.ready().await?;
    let reply: tonic::Response<Key> = client
        .unary(
            tonic::Request::new(Empty {}),
            "/management.ManagementService/GetServerKey".parse()?,
            tonic::codec::ProstCodec::default(),
        )
        .await?;
    use base64::Engine as _;
    ensure!(
        base64::engine::general_purpose::STANDARD
            .decode(reply.into_inner().value)?
            .len()
            == 32
    );
    Ok(())
}

async fn start(root: &Path, name: &str) -> Result<Engine> {
    std::fs::create_dir_all(root.join(name))?;
    let mut params = StartParams {
        node_name: name.into(),
        state_dir: root.join(name).to_string_lossy().into_owned(),
        core_data_addr: "127.0.0.1:1".parse()?,
        ipc_token_hex: String::new(),
        listen_port: 7733,
        driver_config: Default::default(),
    };
    params
        .driver_config
        .insert("ice_mode".into(), "direct".into());
    params.driver_config.insert(
        "setup_key_file".into(),
        root.join("netbird.key")
            .to_string_lossy()
            .to_string()
            .into(),
    );
    Engine::open(params).await
}
async fn check(a: &Engine, b: &Engine) -> Result<()> {
    let mut buf = [0; 128];
    for _ in 0..30 {
        let challenge = rand::random::<[u8; 32]>();
        a.send(&challenge, b.local).await?;
        if let Ok(Ok((n, from, flags))) = timeout(Duration::from_secs(1), b.recv(&mut buf)).await {
            if n == 32 && from == a.local && flags == 0 && buf[..n] == challenge {
                return Ok(());
            }
        }
    }
    anyhow::bail!("no authenticated direct UDP payload")
}
#[tokio::test]
#[ignore = "registers two nodes with dedicated setup credentials"]
async fn public_pair() -> Result<()> {
    let root = std::path::PathBuf::from(std::env::var("HOME")?).join(".config/braid-test");
    let file = root.join("netbird.key").symlink_metadata()?;
    ensure!(file.is_file() && file.len() > 0);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(file.permissions().mode() & 0o077 == 0);
    }
    let mut a = timeout(Duration::from_secs(45), start(&root, "braid-test-a")).await??;
    let mut b = timeout(Duration::from_secs(45), start(&root, "braid-test-b")).await??;
    ensure!(a.local != b.local);
    let mut connected = false;
    for _ in 0..50 {
        if [&a, &b].into_iter().zip([&b, &a]).all(|(x, y)| {
            x.peers().peers.iter().any(|p| {
                p.underlay_ip == y.local.ip() && matches!(p.path, PathKind::Direct) && p.online
            })
        }) {
            connected = true;
            break;
        }
        sleep(Duration::from_secs(1)).await;
    }
    ensure!(connected, "direct handshake not established");
    for _ in 0..3 {
        check(&a, &b).await?;
        check(&b, &a).await?;
    }
    println!("Direct UDP confirmed in both directions, 3 authenticated payloads each");
    a.stop().await?;
    b.stop().await?;
    Ok(())
}
