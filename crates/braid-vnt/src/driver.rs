#[cfg(feature = "embed")]
mod embedded;
#[cfg(feature = "embed")]
pub use embedded::{open, self_test};

#[cfg(not(feature = "embed"))]
use crate::sidecar::Backend;
#[cfg(not(feature = "embed"))]
use braid_proto::rpc::StartParams;

#[cfg(not(feature = "embed"))]

pub async fn open(_params: &StartParams) -> anyhow::Result<Backend> {
    anyhow::bail!("live engine unavailable in this build; use mock_loopback for local testing")
}

#[cfg(not(feature = "embed"))]

pub async fn self_test() -> anyhow::Result<&'static str> {
    Ok("live engine not included")
}
