//! Test peer for exercising phone VPN traffic without changing the host routing table.
use braid_core::{
    config::BraidConfig,
    engine::{BraidEngine, EngineOptions},
    identity::Identity,
    tun::ChannelPacketDevice,
};
use std::{path::PathBuf, sync::Arc};
fn checksum(bytes: &[u8]) -> [u8; 2] {
    let mut sum = bytes
        .chunks(2)
        .map(|b| u16::from_be_bytes([b[0], *b.get(1).unwrap_or(&0)]) as u32)
        .sum::<u32>();
    while sum > 65535 {
        sum = (sum & 65535) + (sum >> 16)
    }
    (!(sum as u16)).to_be_bytes()
}
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let path = PathBuf::from(std::env::args().nth(1).expect("test config"));
    let dir = path.parent().unwrap();
    let cfg = BraidConfig::load(&path)?;
    let local = cfg.overlay.ip.octets();
    let id = Identity::load(cfg.private_key_path(dir))?;
    let opts = EngineOptions::from_config(&cfg, dir)?;
    let (device, mut port) = ChannelPacketDevice::new(cfg.overlay.mtu, 128);
    let _engine = BraidEngine::start(cfg, id, Arc::new(device), opts).await?;
    while let Some(mut packet) = port.recv().await {
        if packet.len() < 28
            || packet[0] != 0x45
            || packet[9] != 1
            || packet[16..20] != local
            || packet[20] != 8
            || packet[21] != 0
            || checksum(&packet[20..]) != [0, 0]
        {
            continue;
        }
        for i in 12..16 {
            packet.swap(i, i + 4)
        }
        packet[20] = 0;
        packet[22] = 0;
        packet[23] = 0;
        let sum = checksum(&packet[20..]);
        packet[22..24].copy_from_slice(&sum);
        port.send(packet).await?;
        println!("echo reply");
    }
    Ok(())
}
