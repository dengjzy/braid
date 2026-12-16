# Braid components

[Single-process architecture](SINGLE_PROCESS.md) · [Build instructions](BUILD.md) · [Channel profiles](CHANNEL_PROFILES.md)

| Source | Responsibility |
| --- | --- |
| `crates/braid-cli` | Desktop lifecycle, commands, installation and diagnostics |
| `crates/braid-core` | Sessions, routing, device pairing, direct discovery, exit policy and local HTTP panel |
| `crates/braid-proto` | Wire format, replay protection and traffic classification |
| `crates/braid-direct`, `braid-udp4`, `braid-identity` | UDP transports and device identity |
| `crates/braid-native`, `braid-ts`, `braid-netbird`, `braid-et`, `braid-vnt`, `braid-zt`, `braid-zt-wire` | Embedded channel implementations and adapters |
| `webui/` | React panel compiled into the desktop executable |
| `crates/braid-mobile`, `mobile/` | Shared mobile engine and platform clients |
| `bundle/`, `vendor/` | Packaging scripts, manifests and vendored dependencies |
| `tests/` | Linux network namespace, NAT and roaming checks |

[Original design](DESIGN.md) and [sidecar protocol](SIDECAR_PROTOCOL.md) document the earlier process layout.
