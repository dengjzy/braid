#![cfg(feature = "single-process")]

use braid_core::config::{DriverKind, DriversConfig};

#[test]
fn only_linked_channels_are_available() {
    use DriverKind::*;
    assert!(DriversConfig::available(Direct));
    for (driver, selected) in [
        (
            Tailscale,
            cfg!(any(feature = "tailscale", feature = "tailscale-rs")),
        ),
        (Netbird, cfg!(feature = "netbird")),
        (Zerotier, cfg!(feature = "zerotier")),
        (Easytier, cfg!(feature = "easytier")),
        (Vnt, cfg!(feature = "vnt")),
    ] {
        assert_eq!(
            DriversConfig::available(driver),
            selected || cfg!(feature = "embedded"),
            "{driver}"
        );
    }
}
