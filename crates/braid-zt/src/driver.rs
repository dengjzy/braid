#[cfg(all(unix, feature = "libzt"))]
mod native;
#[cfg(all(unix, feature = "libzt"))]
pub use native::{open, self_test};

#[cfg(not(all(unix, feature = "libzt")))]
use crate::sidecar::Backend;
#[cfg(not(all(unix, feature = "libzt")))]
use braid_proto::rpc::StartParams;

#[cfg(not(all(unix, feature = "libzt")))]
pub async fn open(_params: &StartParams) -> anyhow::Result<Backend> {
    anyhow::bail!("live engine unavailable in this build; use mock_loopback for local testing")
}

#[cfg(not(all(unix, feature = "libzt")))]
pub async fn self_test() -> anyhow::Result<&'static str> {
    Ok("live engine not included")
}
