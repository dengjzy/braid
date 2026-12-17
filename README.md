![Braid — One IP. Many paths.](docs/assets/braid.svg)

[Website](https://dengjzy.github.io/braid/) · **English** · [简体中文](README.zh-CN.md) · [Quick start](docs/START.md) · [How it works](docs/SINGLE_PROCESS.md) · [Components](docs/COMPONENTS.md)

# Braid

Give each device one private IP. Braid measures the paths between devices and can switch paths when a link fails. Keep using the same address for SSH, file transfers or remote desktop.

## Download [v0.1.0](https://github.com/dengjzy/braid/releases/tag/v0.1.0) · Developer preview

| Platform | Download | Launch |
| --- | --- | --- |
| Windows x64 | [ZIP](https://github.com/dengjzy/braid/releases/download/v0.1.0/Braid-0.1.0-windows-x64.zip) | Extract and open Start.cmd. Wintun included. |
| macOS · Apple Silicon | [ZIP](https://github.com/dengjzy/braid/releases/download/v0.1.0/Braid-0.1.0-macos-arm64.zip) | Extract and open Start.command. Not notarized. |
| Linux x64 | [TAR.XZ](https://github.com/dengjzy/braid/releases/download/v0.1.0/Braid-0.1.0-linux-x64.tar.xz) | Extract and run bash start.sh. Requires glibc 2.39+. |
| Android ARM64 | [APK](https://github.com/dengjzy/braid/releases/download/v0.1.0/Braid-0.1.0-android-arm64.apk) | Most phones. Test signature. |

[SHA-256](https://github.com/dengjzy/braid/releases/download/v0.1.0/SHA256SUMS) · [MIT](LICENSE) · [Third-party notices](THIRD_PARTY_NOTICES.md) · [Developer build guide](docs/BUILD.md)

Choose 1 for a system tunnel with network privileges, or 2 for pairing and management only. Keep the terminal open.

## Install with an AI agent

Paste this into Claude Code, Codex, OpenCode, Cursor, or another coding assistant with terminal access:

```text
Read https://dengjzy.github.io/braid/SKILL.md and install, configure, and verify Braid on this machine. Ask me before privilege elevation or approving pairing codes.
```

You can also point the agent directly at [SKILL.md](SKILL.md) (includes SHA-256 verification, service setup, pairing, and `journalctl` / panel log diagnostics).

## Try two computers on a LAN

Start with Direct. No provider account or relay is needed for this test. Generate a one-time invitation and scan it on the second computer, then run three probes and compare the per-link and combined results.

[Run the two-node walkthrough →](docs/START.md)

| You want to… | Start with |
| --- | --- |
| Connect devices that already reach each other | Direct over LAN or reachable IPv6 |
| Use an existing private network | An optional Tailscale, NetBird, EasyTier, VNT or ZeroTier channel |
| Understand a slow connection | `braid status` and `braid ping <peer>` |
| Keep traffic moving after a link fails | Configure a second independent path and test failover |

The desktop packages include all six engines. Optional channels may need credentials or network settings. Redundancy depends on having another working path. A private IP alone does not guarantee reachability.

## What’s in this repository?

The embedded build runs all six channels in a single desktop process. This tree includes the Rust core, CLI, web panel, Android preview and iOS source. Android can join a desktop using a one-time QR code. Local pairing works offline. Remote pairing requires a reachable DERP relay and supports multiple peers sharing that relay.

[Build the desktop app](docs/BUILD.md) · [Pair a phone](docs/MOBILE_RELEASES.md) · [Channel support and limits](docs/CLOUD.md)

[Architecture](docs/SINGLE_PROCESS.md) · [Channel lifecycle](docs/LAZY_CHANNELS.md) · [Upgrading](docs/UPGRADING.md)

## LAN pairing · Development preview

Two desktop test instances and one Android emulator on a single Dell host. Public Internet access was blocked for these test processes. Each node reported two reachable peers over Direct. For the cellular relay and Android preview test results, see [field notes](docs/R27.md).

<p align="center">
  <img src="docs/assets/desktop.png" width="70%" alt="Braid desktop · 2/2 online">
  <img src="docs/assets/mobile.png" width="28%" alt="Braid Android · 2/2 online">
</p>

## Contribute

[Report an issue](https://github.com/dengjzy/braid/issues/new) with the OS, commit, channel and a minimal reproduction. Redact tickets, node addresses and identifying details. Never post a private key or provider credential.

Review [third-party notices](THIRD_PARTY_NOTICES.md) before redistributing binaries, particularly the EasyTier LGPL obligations.
