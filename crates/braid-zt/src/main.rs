mod driver;
mod sidecar;

const DRIVER: &str = "zerotier";

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    sidecar::run().await
}
