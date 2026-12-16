# Braid components

[Single-process architecture](SINGLE_PROCESS.md) · [Build instructions](BUILD.md) · [Channel profiles](CHANNEL_PROFILES.md)

| Source | Responsibility |
| --- | --- |
| `crates/braid-cli` | Desktop lifecycle, commands, installation and diagnostics |
| `crates/braid-core` | Sessions, routing, shared channel scoring, device pairing, direct discovery, exit policy and local HTTP panel |
| `crates/braid-proto` | Wire format, replay protection and traffic classification |
| `crates/braid-direct`, `braid-udp4`, `braid-identity` | UDP transports and device identity |
| `crates/braid-native`, `braid-ts`, `braid-netbird`, `braid-et`, `braid-vnt`, `braid-zt`, `braid-zt-wire` | Embedded channel implementations and adapters |
| `webui/` | React panel compiled into the desktop executable |
| `crates/braid-mobile`, `mobile/` | Shared mobile engine and platform clients |
| `bundle/`, `vendor/` | Packaging scripts, manifests and vendored dependencies |
| `tests/` | Linux network namespace, NAT and roaming checks |

## Channel interface

The router owns [channel lifecycles](../crates/braid-core/src/engine/channel.rs). The [I/O task](../crates/braid-core/src/engine/channel/io.rs) opens a Direct socket or a [library bridge](../crates/braid-native/src/lib.rs). Each bridge passes [typed packets](../crates/braid-proto/src/channel.rs) through bounded queues. [Control messages](../crates/braid-proto/src/control.rs) coordinate [channel residency](LAZY_CHANNELS.md) between peers.

## Regression checks

- `cargo test --locked -p braid-core --features embedded --test embedded` exercises the six-channel lifecycle, retry, sleep and recovery.
- `cargo test --locked -p braid-cli --features minimal --test channel_profiles` checks the Direct-only build.
- [Network test results and commands](R27.md) cover pairing, roaming and reachability.
