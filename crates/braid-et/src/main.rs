mod driver;
mod sidecar;

const DRIVER: &str = "easytier";

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    sidecar::run().await
}
