use anyhow::{ensure, Result};
use braid_core::{
    config::BraidConfig,
    engine::{BraidEngine, EngineOptions},
    identity::Identity,
    tun::ChannelPacketDevice,
};
use std::{env, net::Ipv4Addr, path::PathBuf, sync::Arc, time::Duration};
fn packet(a: Ipv4Addr, b: Ipv4Addr, i: u8) -> Vec<u8> {
    let mut p = vec![i; 1024];
    p[..28].fill(0);
    p[0] = 0x45;
    p[2] = 4;
    p[8] = 64;
    p[9] = 17;
    p[12..16].copy_from_slice(&a.octets());
    p[16..20].copy_from_slice(&b.octets());
    p[20..26].copy_from_slice(&[0x87, 1, 0x87, 2, 3, 236]);
    let mut sum: u32 = p[..20]
        .chunks_exact(2)
        .map(|v| u16::from_be_bytes([v[0], v[1]]) as u32)
        .sum();
    while sum > 65535 {
        sum = (sum & 65535) + (sum >> 16);
    }
    p[10..12].copy_from_slice(&(!(sum as u16)).to_be_bytes());
    p
}
#[tokio::main]
async fn main() -> Result<()> {
    #[cfg(any(feature = "tailscale-rs", feature = "embedded"))]
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_target(true)
        .with_ansi(false)
        .init();
    let path = PathBuf::from(env::args().nth(1).unwrap()).canonicalize()?;
    let base = path.parent().unwrap();
    let cfg = BraidConfig::load(&path)?;
    ensure!(
        cfg.peers.len() == 1 && !cfg.exit_node.advertise && cfg.exit_node.use_node.is_none(),
        "use an isolated pair"
    );
    let (name, peer) = cfg.peers.iter().next().unwrap();
    let (name, a, b) = (name.clone(), cfg.overlay.ip, peer.ip);
    let identity = Identity::load(cfg.private_key_path(base))?;
    let opts = EngineOptions::from_config(&cfg, base)?;
    let (dev, mut port) = ChannelPacketDevice::new(cfg.overlay.mtu, 64);
    let engine = BraidEngine::start(cfg, identity, Arc::new(dev), opts).await?;
    let h = engine.handle();
    for _ in 0..10 { tokio::time::sleep(Duration::from_secs(4)).await; for c in h.components().await? {println!("channel {} {} {:?}",c.driver.as_str(), c.online,c.sidecar.and_then(|s|s.start).map(|s|s.self_underlay_ip));} }
    if env::args().nth(2).as_deref() == Some("--echo") {
        while let Some(mut packet) = port.recv().await {
            if packet.len() < 28
                || packet[0] != 0x45
                || packet[9] != 1
                || packet[20] != 8
                || packet[21] != 0
                || packet[12..16] != b.octets()
                || packet[16..20] != a.octets()
            {
                continue;
            }
            packet[12..16].copy_from_slice(&a.octets());
            packet[16..20].copy_from_slice(&b.octets());
            packet[20] = 0;
            packet[22] = 0;
            packet[23] = 0;
            let mut sum: u32 = packet[20..]
                .chunks(2)
                .map(|v| u16::from_be_bytes([v[0], v.get(1).copied().unwrap_or(0)]) as u32)
                .sum();
            while sum > 65535 {
                sum = (sum & 65535) + (sum >> 16);
            }
            packet[22..24].copy_from_slice(&(!(sum as u16)).to_be_bytes());
            port.send(packet).await?;
            println!("echo reply");
        }
        return engine.shutdown().await;
    }
    for _ in 0..14 {
        let r = h.ping(&name).await?;
        println!("warmup {:?}", r.fused_ms);
        if r.fused_ms.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let mut seen = std::collections::BTreeSet::new();
    let send = async {
        for i in 1..=12 {
            port.send(packet(a, b, i)).await?;
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        for _ in 0..18 {
            if let Ok(Some(p)) = tokio::time::timeout(Duration::from_secs(1), port.recv()).await {
                if p.len() == 1024 && (1..=12).contains(&p[28]) && p == packet(b, a, p[28]) {
                    seen.insert(p[28]);
                }
            }
            if seen.len() == 12 {
                break;
            }
        }
        println!("verified {}/12 IPv4 datagrams", seen.len());
        Ok::<(), anyhow::Error>(())
    };
    let probes = async {
        for _ in 0..10 {
            let r = h.ping(&name).await?;
            println!("probe {:?} fused {:?}", r.links, r.fused_ms);
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        Ok::<(), anyhow::Error>(())
    };
    tokio::try_join!(send, probes)?;
    tokio::time::sleep(Duration::from_secs(4)).await;
    engine.shutdown().await?;
    ensure!(seen.len() == 12, "incomplete data");
    Ok(())
}
