//! ZeroTier userspace transport. No command-line parsing, IPC or process management.

#[cfg(all(feature = "libzt", any(unix, windows)))]
#[path = "driver/native.rs"]
mod engine;
#[cfg(all(feature = "libzt", any(unix, windows)))]
pub use engine::{open, self_test, Engine};
