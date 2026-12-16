![Braid — One IP. Many paths.](docs/assets/braid.svg)

[Website](https://dengjzy.github.io/braid/) · **English** · [简体中文](README.zh-CN.md) · [Quick start](docs/START.md) · [How it works](docs/SINGLE_PROCESS.md) · [Components](docs/COMPONENTS.md)

# Braid

Give each device one private IP. Braid measures the paths between devices and can switch paths when a link fails. Keep using the same address for SSH, file transfers or remote desktop.

**Developer preview** · [Developer build guide](docs/BUILD.md) · [MIT](LICENSE) · [Third-party licenses](THIRD_PARTY_NOTICES.md)

## Try two computers on a LAN

Start with Direct. No provider account or relay is needed for this test. Generate a one-time invitation and scan it on the second computer, then run three probes and compare the per-link and combined results.

[Run the two-node walkthrough →](docs/START.md)

| You want to… | Start with |
| --- | --- |
| Connect devices that already reach each other | Direct over LAN or reachable IPv6 |
| Use an existing private network | An optional Tailscale, NetBird, EasyTier, VNT or ZeroTier channel |
| Understand a slow connection | `braid status` and `braid ping <peer>` |
| Keep traffic moving after a link fails | Configure a second independent path and test failover |

Extra channels need their respective engines and network settings. Redundancy depends on having another working path. A private IP alone does not guarantee reachability.

## What’s in this repository?

The embedded build runs all six channels in a single desktop process. This tree includes the Rust core, CLI, web panel, Android preview and iOS source. Android can join a desktop using a one-time QR code. Local pairing works offline. Remote pairing requires a reachable DERP relay and supports multiple peers sharing that relay.

[Build the desktop app](docs/BUILD.md) · [Pair a phone](docs/MOBILE_RELEASES.md) · [Channel support and limits](docs/CLOUD.md)

[Architecture](docs/SINGLE_PROCESS.md) · [Channel protocol](docs/SIDECAR_PROTOCOL.md) · [Upgrading](docs/UPGRADING.md)

## LAN pairing · Development preview

Two desktop test instances and one Android emulator on a single Dell host. Public Internet access was blocked for these test processes. Each node reported two reachable peers over Direct. This is a local connectivity test, not a cellular benchmark or a published Android release.

<p align="center">
  <img src="docs/assets/desktop.png" width="70%" alt="Braid desktop · 2/2 online">
  <img src="docs/assets/mobile.png" width="28%" alt="Braid Android · 2/2 online">
</p>

## Contribute

[Report an issue](https://github.com/dengjzy/braid/issues/new) with the OS, commit, channel and a minimal reproduction. Redact tickets, node addresses and identifying details. Never post a private key or provider credential.

Review [third-party notices](THIRD_PARTY_NOTICES.md) before redistributing binaries, particularly the EasyTier LGPL obligations.
