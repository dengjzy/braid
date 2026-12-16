## Architecture

- **Design Spec**: [docs/DESIGN.md](DESIGN.md)
- **Sidecar & Wire Protocol Contract**: [docs/SIDECAR_PROTOCOL.md](SIDECAR_PROTOCOL.md)

## Repository Layout

- `crates/braid-proto`: Shared Sidecar JSON-RPC schemas, loopback UDP IPC framing, Braid wire frames, replay window, IPv4/TCP MSS clamping & packet classifier
- `crates/braid-core`: Rust daemon core (`braid0` TUN, Ed25519+X25519 handshake, ChaCha20-Poly1305 transport, adaptive link probing & scoring, Top-2 duplication, Direct driver, Sidecar supervisor, hosts sync)
- `crates/braid-cli`: `braid` binary (daemon runner + CLI management commands)
- `crates/braid-et` / `crates/braid-vnt` / `crates/braid-zt`: Independent Rust Sidecar packages (isolated `Cargo.lock` to avoid upstream dependency clashes)
- `sidecars/braid-ts` / `sidecars/braid-nb`: Independent Go Sidecar modules (`tsnet` and NetBird `client/embed`)
- `bundle/`: Component manifest and packaging scripts
