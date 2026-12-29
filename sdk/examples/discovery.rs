//! List reachable overlay targets without probing them.
use unibraid_sdk::Client;

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let addr = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:7747".into());
    let client = Client::new(addr.parse()?)?;
    let status = client.status().await?;
    println!(
        "{}: {}/{} reachable",
        status.overlay_ip, status.reachable, status.devices
    );
    for device in client.devices().await? {
        if let Some(path) = device.paths.iter().find(|p| p.primary && p.state == "up") {
            println!(
                "{} via {} ({:?} ms)",
                device.overlay_ip,
                path.channel.as_deref().unwrap_or("unknown"),
                path.rtt_ms
            );
        }
    }
    Ok(())
}
