# Braid

Multi-underlay P2P overlay network in **Rust + Go**: combines Direct (LAN/IPv6), Tailscale, NetBird, EasyTier, VNT, and ZeroTier into a single unified IP (`10.173.0.0/16`) with L3 packet-level multipath routing, 2048-bit sliding-window deduplication, and seamless failover for SSH and ping.

## Architecture

- **Design Spec**: [docs/DESIGN.md](docs/DESIGN.md)
- **Sidecar & Wire Protocol Contract**: [docs/SIDECAR_PROTOCOL.md](docs/SIDECAR_PROTOCOL.md)

## Repository Layout

- `crates/braid-proto`: Shared Sidecar JSON-RPC schemas, loopback UDP IPC framing, Braid wire frames, replay window, IPv4/TCP MSS clamping & packet classifier
- `crates/braid-core`: Rust daemon core (`braid0` TUN, Ed25519+X25519 handshake, ChaCha20-Poly1305 transport, adaptive link probing & scoring, Top-2 duplication, Direct driver, Sidecar supervisor, hosts sync)
- `crates/braid-cli`: `braid` binary (daemon runner + CLI management commands)
- `crates/braid-et` / `crates/braid-vnt` / `crates/braid-zt`: Independent Rust Sidecar packages (isolated `Cargo.lock` to avoid upstream dependency clashes)
- `sidecars/braid-ts` / `sidecars/braid-nb`: Independent Go Sidecar modules (`tsnet` and NetBird `client/embed`)
- `bundle/`: Component manifest and packaging scripts
- `lab/`: Fault-injection and failover verification scripts

## Running a node

```sh
braid keygen --out identity.key            # prints the public key
braid invite --config braid.yaml           # ticket another node consumes
braid join <ticket> --config braid.yaml --ip 10.173.0.40 --name laptop
sudo braid install --config braid.yaml     # systemd / launchd, starts at boot
braid status                               # peer × channel matrix
```

`braid up` serves a read-only panel on `127.0.0.1:7735`; `--no-ui` disables it and
`--no-open` keeps it from opening a browser.

## Licensing

MIT, see [LICENSE](LICENSE). The bundled channel engines keep their own licenses — one of
them (EasyTier, LGPL-3.0) constrains binary redistribution. Read
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) before shipping a bundle from
`bundle/build.sh`.
