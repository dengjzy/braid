//! Adapter for the legacy source-tree protocol fixture only.
use crate::sidecar::Backend;
use braid_proto::rpc::StartParams;

#[cfg(feature = "embed")]
pub use braid_vnt::self_test;

#[cfg(feature = "embed")]
pub async fn open(params: &StartParams) -> anyhow::Result<Backend> {
    let socket = braid_vnt::open(params).await?;
    Ok(Backend {
        addr: socket.local_addr(),
        detail: braid_vnt::Engine::DETAIL,
        socket: Box::new(socket),
    })
}

#[cfg(feature = "embed")]
#[async_trait::async_trait]
impl crate::sidecar::Underlay for braid_vnt::Engine {
    async fn send_to(&mut self, payload: &[u8], peer: std::net::SocketAddr) -> std::io::Result<()> {
        braid_vnt::Engine::send_to(self, payload, peer).await
    }

    async fn recv_from(
        &mut self,
        buf: &mut [u8],
    ) -> std::io::Result<(usize, std::net::SocketAddr)> {
        let (n, peer, _) = braid_vnt::Engine::recv_from(self, buf).await?;
        Ok((n, peer))
    }

    async fn shutdown(&mut self) {
        let _ = braid_vnt::Engine::shutdown(self).await;
    }
}

#[cfg(not(feature = "embed"))]
pub async fn open(_params: &StartParams) -> anyhow::Result<Backend> {
    anyhow::bail!("live engine unavailable in this build; use mock_loopback for local testing")
}

#[cfg(not(feature = "embed"))]
pub async fn self_test() -> anyhow::Result<&'static str> {
    Ok("mock-only protocol fixture (live engine not included)")
}
