//! EasyTier userspace transport. Embedded channel library.

#[cfg(feature = "embed")]
#[path = "driver/embedded.rs"]
mod engine;

#[cfg(feature = "embed")]
use braid_udp4 as udp4;
#[cfg(feature = "embed")]
pub use engine::{open, Engine};
