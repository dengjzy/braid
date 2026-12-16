//! EasyTier userspace transport. No command-line parsing, IPC or process management.

#[cfg(feature = "embed")]
#[path = "driver/embedded.rs"]
mod engine;
#[cfg(all(feature = "sidecar", feature = "embed"))]
pub use engine::self_test;
#[cfg(feature = "embed")]
pub use engine::{open, Engine};
#[cfg(feature = "embed")]
use braid_udp4 as udp4;
