pub mod dns_server;
#[allow(clippy::module_inception)]
pub mod instance;

pub mod listeners;

mod public_ipv6_provider;

pub mod proxy_cidrs_monitor;

#[cfg(feature = "tun")]
pub mod virtual_nic;

// Only EasyTier's virtual NIC starts this relay. Keep its portable tests.
#[cfg(any(all(windows, feature = "tun"), all(test, not(windows))))]
pub(crate) mod windows_udp_broadcast;
