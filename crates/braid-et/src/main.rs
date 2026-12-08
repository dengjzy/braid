mod driver;
mod sidecar;
#[cfg(feature = "embed")]
mod udp4;

const DRIVER: &str = "easytier";

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    sidecar::run().await
}
