# Updating the bundled channel engines

Each channel is compiled from a pinned upstream. Nothing is installed system-wide, so an update
is: bump the pin, rebuild the bundle, run the protocol tests. The Sidecar wire contract in
[`SIDECAR_PROTOCOL.md`](SIDECAR_PROTOCOL.md) does not change unless a driver starts or stops
talking to its engine in a new way.

## Pinned versions

| Channel | Pin lives in | Current pin |
|---|---|---|
| Tailscale | `sidecars/braid-ts/go.mod` | `tailscale.com v1.106.4` |
| NetBird | `sidecars/braid-nb/go.mod` | `github.com/netbirdio/netbird v0.85.0` |
| EasyTier | `crates/braid-et/Cargo.toml` | git `8428a89d2dabc94c97d370ec607c6ca142473626` (2.6.4) |
| VNT | `crates/braid-vnt/Cargo.toml` | git `a82933a7a8324febaa1f81cd3feec9387f3a6171` (1.2.17) |
| ZeroTier | `crates/braid-zt/scripts/build-libzt.sh` | git `a707ea6ae0910efdc1125d04758c411e2e9ea4f9` |

## Go sidecars (Tailscale, NetBird)

```sh
cd sidecars/braid-ts
go get tailscale.com@v1.108.0
go mod tidy
go test ./... && ./bin/braid-ts --self-test
```

NetBird pins a required `replace` for `easyjson`; if `go mod tidy` drops it, restore it from
`go.mod` before building.

## Rust sidecars (EasyTier, VNT)

The adapters touch upstream internals (`PeerManager::send_msg_by_ip`,
`get_peer_packet_receiver`, VNT's custom device trait), so a bump usually needs a code change:

```sh
cd crates/braid-et
cargo update -p easytier            # or edit rev = "..." in Cargo.toml
cargo test --locked --features embed
```

Build with the feature on, or you silently get the mock driver: it starts, reports a synthetic
`self_underlay_ip`, and forwards nothing. `tests/` in each crate drives a real engine.

Build the Windows x64 EasyTier sidecar from the repository root with the Rust
`x86_64-pc-windows-gnu` target, MinGW-w64 binutils and `protoc` on `PATH`.

```sh
cargo build --locked --manifest-path crates/braid-et/Cargo.toml \
  --release --features embed --target x86_64-pc-windows-gnu
```

The GNU build generates a delay import for `Packet.dll` from `Packet.def`. The
usual Windows adapter enumeration and UDP, TCP and WebSocket transports work
without Npcap. EasyTier's fallback to pnet adapter enumeration requires a
compatible `Packet.dll`. If a dependency bump changes the pnet Windows ABI,
update `Packet.def` and run `braid-et.exe --self-test` on Windows.

## ZeroTier

```sh
crates/braid-zt/scripts/build-libzt.sh
cd crates/braid-zt && cargo build --release --features libzt
```

The script clones the pinned libzt revision, submodules included, and stages `libzt.dylib` /
`libzt.so` next to the sidecar. `braid-zt` `dlopen`s that file from its own directory at runtime,
so the shared library must ship beside the binary.

Two upstream issues are handled in the script: CMake 4 needs `CMAKE_POLICY_VERSION_MINIMUM=3.5`,
and GCC 14 needs `<stdexcept>` in the vendored prometheus headers.

## Rebuilding the bundle

```sh
bundle/build.sh --with-rust-sidecars      # Go toolchain, cargo and cmake required
dist/braid-<version>-<os>-<arch>/manifest.lock
```

`manifest.lock` records a SHA-256 per component; the supervisor refuses to launch a sidecar that
does not match. Bump the versions in `Cargo.toml`, `go.mod` and the packaging script together so
the manifest and the binaries describe the same build.

## Verifying an update

```sh
cargo test --workspace
(cd sidecars/braid-ts && go test ./...) && (cd sidecars/braid-nb && go test ./...)
(cd crates/braid-et && cargo test --locked --features embed)
(cd crates/braid-vnt && cargo test --locked --features embed)
(cd crates/braid-zt && cargo test --locked --features libzt)
```

Then start two nodes with only the bumped channel enabled and check `braid status` shows the
expected `Up` link, plus `braid ping <peer>` returns replies on that link alone.

## Credential lifetimes

Tailscale auth keys expire (default 90 days) and a braid node is a separate tailnet device, so
every node drops off at once when the key expires. ZeroTier members need authorizing unless the
network allows auto-authorize. NetBird setup keys can be reusable and non-expiring; prefer that
for nodes that run unattended.
