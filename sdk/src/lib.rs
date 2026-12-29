//! Braid loopback API v1. Requires a Tokio runtime.
mod client;
pub use client::*;

// The standalone SDK uses HTTP only.
fn http_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
}
