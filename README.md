![Braid — One IP. Many paths.](docs/assets/braid.svg)

[Website](https://dengjzy.github.io/braid/) · **English** · [简体中文](README.zh-CN.md) · [Quick start](docs/START.md) · [How it works](docs/SINGLE_PROCESS.md) · [Components](docs/COMPONENTS.md)

# Braid

Give each device one private IP. Braid measures the paths between devices and can switch paths when a link fails. Keep using the same address for SSH, file transfers or remote desktop.

## Build Braid

The v0.1.0 downloads have been withdrawn. Use the [desktop build guide](docs/BUILD.md)
or [mobile build guide](docs/MOBILE_RELEASES.md). Check [Releases](https://github.com/dengjzy/braid/releases)
for new packages and their checksums.

[MIT](LICENSE) · [Third-party notices](THIRD_PARTY_NOTICES.md)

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

[Architecture](docs/SINGLE_PROCESS.md) · [Membership and sync (中文)](docs/MEMBERSHIP.md) · [Channel lifecycle](docs/LAZY_CHANNELS.md) · [Diagnostics](docs/DIAGNOSTICS.md) · [Upgrading](docs/UPGRADING.md)

### Development builds

Braid shares one engine across the [desktop panel](docs/DESKTOP.md), headless service and [membership CLI](docs/MEMBERSHIP_CLI.md). Applications can opt into the [read-only v1 API and Rust SDK](docs/API_V1.md). Personal networks remain the default. Switching to managed membership pauses traffic until the other devices verify and import the signed roster. Read the [migration guide](docs/MEMBERSHIP.md) first. The [default download](docs/SIZE.md) includes all six channels. Rune is optional.

Choose a dedicated IPv4 subnet, for example `braid init --cidr 172.29.73.0/24 --ip 172.29.73.10`. Give each peer a unique address in that subnet before [pairing](docs/CLI_LAB.md). **Network → Channels** links to the [official enrollment pages](docs/CLOUD.md).

Use **Settings → Logs & diagnostics** or run `braid doctor --live` against the local node. `braid logs --level warn` shows recent problems. `braid diagnose --export report.json` saves a redacted report locally. Online release checks require an explicitly configured signed index and trusted publisher key. Installation requires confirmation. The v0.1.0 downloads above predate these changes.

## LAN pairing · Development preview

Two desktop test instances and one Android emulator on a single Linux host. Public Internet access was blocked for these test processes. Each node reported two reachable peers over Direct. For the cellular relay and Android preview test results, see [field notes](docs/R27.md).

<p align="center">
  <img src="docs/assets/desktop.png" width="70%" alt="Braid desktop · 2/2 online">
  <img src="docs/assets/mobile.png" width="28%" alt="Braid Android · 2/2 online">
</p>

## Contribute

The [development plan](docs/DEVELOPMENT_PLAN.md) and [Braid Benchmark guide](docs/BENCHMARK.md) cover testing between Windows and Linux on separate networks. For repeatable local failover tests on Linux, run `python3 -B tests/agent.py bench --json`.

Run `python3 tests/agent.py quick` for a first check or `python3 tests/agent.py UB-ROAM --json` to reproduce LAN changes in isolated Linux namespaces. See the [case matrix and maintenance workflow](docs/TESTING.md) for prerequisites and acceptance criteria.

[Report an issue](https://github.com/dengjzy/braid/issues/new?template=bug_report.md) with the OS, commit, channel and a minimal reproduction. Redact tickets, node addresses and identifying details. Never post a private key or provider credential.

Review [third-party notices](THIRD_PARTY_NOTICES.md) before redistributing binaries, particularly the EasyTier LGPL obligations.
