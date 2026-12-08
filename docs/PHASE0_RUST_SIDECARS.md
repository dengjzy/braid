# Phase 0 — Rust sidecar verification

**Host:** macOS 15.7.7 (24G720), arm64, unprivileged user (UID 501);
`rustc 1.95.0 (59807616e)` targeting `aarch64-apple-darwin`, Apple Clang
17.0.0 (`clang-1700.6.4.2`), CMake 4.5.1, and `libprotoc 36.2`.
Findings are for this host, not for Linux, Windows, or WAN/NAT conditions.

## Capability matrix

| Engine | Pinned or inspected upstream | No-system-TUN bidirectional UDP | macOS arm64 evidence | MVP-2 recommendation |
| --- | --- | --- | --- | --- |
| EasyTier | [`v2.6.4`](https://github.com/EasyTier/EasyTier/tree/8428a89d2dabc94c97d370ec607c6ca142473626), crate `easytier` 2.6.4 (latest stable GitHub release; sparse index ended at 2.0.3) | **Confirmed** for embedded IPv4 UDP | No-TUN Rust library and `braid-et --features embed` built. Two actual sidecar processes exchanged UDP in both directions, without a proxy or test-mode underlay. | Pin the working embed; evaluate the new core packet-plane API before upgrading. No subprocess or TUN needed for the tested version. |
| VNT | [`v2.0.13`](https://github.com/vnt-dev/vnt/tree/eacf686f9be25d839242f03ac97238d83c48b638), `vnt-core` 2.0.13; adapter pins [`v1.2.17`](https://github.com/vnt-dev/vnt/tree/a82933a7a8324febaa1f81cd3feec9387f3a6171), library `vnt` 1.2.16 | **Confirmed** for the legacy custom device; **Partial** for 2.x (configured mappings, no equivalent public raw packet pair found) | Current `vnt-core` built with and without `quic`. The legacy embed built and two actual sidecar processes exchanged UDP through a local VNT deployment. | Keep 1.x as a compatibility prototype only. Seek paired packet ingress/egress hooks in 2.x before shipping; explicitly validate its fixed UDP mappings if used as a fallback. |
| ZeroTier | Published `libzt` 0.1.2; GitHub [`a707ea6ae0910efdc1125d04758c411e2e9ea4f9`](https://github.com/zerotier/libzt/tree/a707ea6ae0910efdc1125d04758c411e2e9ea4f9), Rust package also 0.1.2 | **Partial**: real userspace `SOCK_DGRAM` creation and bind confirmed; no authorized two-node exchange run | Registry crate failed in bindgen. GitHub Rust binding built with a staged static archive. `braid-zt --features libzt` loaded the pinned arm64 dylib, initialized a native node, and bound an lwIP UDP socket. | Build and hash the native artifact on native CI runners. Gate rollout on an authorized two-node UDP run, lifecycle tests, and SDK packaging on all target platforms. |

### EasyTier

- Upstream build: `cargo build --locked -p easytier --lib --no-default-features --features socks5,wireguard,websocket` (passed, about 4 min). The sidecar's `embed` feature uses `wireguard,websocket`, not `tun` or `socks5`. The host `protoc` sufficed.
- The `Instance` in `easytier/src/instance/instance.rs` exposes `get_peer_manager()` and `get_peer_packet_receiver()`. The adapter injects an IPv4 UDP packet with `PeerManager::send_msg_by_ip(ZCPacket::new_with_payload(...), dst_ip, ...)` and receives/decode-checks the peer packet from that queue. `VirtualNic` is not needed. `PeerPacketFilter` is also public, but the queue is sufficient with the proxy disabled.
- **Important distinction:** with the runtime `no_tun = true` flag, `IpProxy` starts and `UdpProxy` consumes UDP addressed to the node's virtual IPv4 address, forwarding to host loopback instead of the packet queue. The first two-node test timed out with that flag. Compiling out `tun` and leaving the runtime proxy switch off (no exit node or proxy CIDRs) passed. SOCKS5 UDP and port-forward rules proxy specific traffic; neither is needed or being represented as the raw hook.
- Also inspected prerelease [`v2.7.1`](https://github.com/EasyTier/EasyTier/tree/0d9c52b169dc2112687ddefcf571cd01d383193c) and `main` as observed at `d6a1b6dc5cd66d6fba2771df81a75519587085f5` (2.7.1). The preview splits out the `easytier-core` library, with `new_with_packet_egress`, `PacketEgressHost`, and `send_ip_packet`; not built or integrated in this pass.

### VNT

- `vnt`, `vnt-cli`, and `vn-link` were absent from the crates.io sparse index. `vnt-dev/vn-link` returned 404; `vn-link` 1.2.16 is a workspace package in the legacy VNT tag.
- 2.x builds: `cargo build --locked -p vnt-core --no-default-features` and the same with `--features quic` (both passed; vendored `protoc` is preferred by its `build.rs`). `vnt-core::core::NetworkManager` (alias `NetworkInstance`) accepts `DeviceMode::No`. That mode routes through `InternalNatInbound` and leaves the device receive half absent. `start_device` requires Tun/Tap; `start_device_fd` is not an in-memory packet callback. The old `no_tun` config key was replaced by `device_mode = "no"`. `PortMapping` with `quic` provides socket forwarding to a configured target, not arbitrary destination UDP plus an inbound callback preserving the original peer endpoint. No runtime mapping test was performed.
- Legacy build: `cargo build -p vnt --no-default-features --features server_encrypt,chacha20_poly1305` passed (legacy upstream emitted three warnings when built directly; it uses pure Rust protobuf generation). `vnt::core::Vnt::new_device(DeviceWrite)` delivers raw IP to the custom writer, and `ipv4_packet_sender().send_ip(...)` injects IPv4 packets. Those are the same hooks used by `vn-link` with its lwIP stack. `PacketHandler` in `handle::recv_data` is internal dispatch, not the adapter receive callback. `integrated_tun` is not enabled.
- The ignored live test was run explicitly with a locally built [`vnts v1.2.12`](https://github.com/vnt-dev/vnts/tree/5734b9042431294263ba13c3ea1120a2afceeff1) (`cargo build`). Both sidecars registered against that server using a disposable token, then exchanged a 1232-byte datagram and an independently originated reverse datagram. No public VNT account or server was used. This does not establish compatibility between the 1.x adapter and a 2.x server.

### ZeroTier

- `zerotier-sockets` was absent from the crates.io sparse index. The registry `libzt` 0.1.2 package uses `bindgen 0.58`, does not include/build the native library, and expects `-lzt`. `cargo build --locked` failed before link with `"zts_net_info_t_struct_(unnamed_at_src/include/ZeroTierSockets_h_816_5)" is not a valid Ident` (old bindgen with the installed libclang).
- GitHub's package uses `bindgen 0.65.1`. A pristine `cargo build --locked` in `pkg/crate/libzt` failed at `build.rs:11` with `Os { code: 2, kind: NotFound, message: "No such file or directory" }` because `../../../dist/native/lib` was absent. Staging the CMake `libzt.a` there allowed the GitHub Rust build to finish (upstream lint warnings). The binding exposes `ZeroTierNode` plus `udp::UdpSocket::{bind,send_to,recv_from}`, backed by `ZTS_SOCK_DGRAM`.
- Bare CMake configure failed at `CMakeLists.txt:1 (cmake_minimum_required)` with **`Compatibility with CMake < 3.5 has been removed from CMake.`** The policy override `-DCMAKE_POLICY_VERSION_MINIMUM=3.5` let Apple Clang configure and build the archives and dylib. The full default target still failed in `test/selftest.c:1756:53`: **`incompatible function pointer types passing 'void ()' to parameter of type 'void * _Nullable (* _Nonnull)(void * _Nullable)' [-Wincompatible-function-pointer-types]`** at the `pthread_create(..., test_pre_service_fuzz, ...)` call. This is an upstream C test signature failure, not a library compile failure.
- [`scripts/build-libzt.sh`](../crates/braid-zt/scripts/build-libzt.sh) fetches the pinned source plus its pinned submodules, sets the CMake policy floor, disables the broken host test target, builds `zt-shared` in Release, and stages `libzt.dylib` alongside the debug binary. Verified arm64 with `file`. For CI, keep that explicit library target; fix the pthread signature upstream before enabling its C test suite. If choosing the upstream Rust wrapper later, use the GitHub bindgen revision and stage its static archive before invoking Cargo.
- The sidecar feature uses a narrow runtime loader for the real pinned C ABI rather than writing a native archive into Cargo's dependency checkout or requiring a system install. It opens `zts_socket(AF_INET, SOCK_DGRAM, 0)`, uses nonblocking `zts_bsd_sendto`/`recvfrom`, and polls lwIP (its descriptor is not an OS fd). The staged `--self-test` initializes the node, opens and binds a socket to `0.0.0.0:0` inside lwIP, and shuts down without joining a network. It does **not** prove authorization, online readiness, or overlay packet delivery.

## Sidecar verification and use

Each crate is a standalone package with its own lockfile and `braid-proto` path dependency. The default binary is mock-only and rejects a non-mock start. All three accept `--control-sock <path>` and `--self-test`. The common protocol source is intentionally kept identical in the three packages so each ships without depending on another engine's crate; update the three copies together.

| Package | `cargo build --locked` / `cargo test --locked` | `cargo build --locked --features ...` / `cargo test --locked --features ...` |
| --- | --- | --- |
| `braid-et` | Pass / 6 tests | `embed`: pass / 8 tests, including real two-process exchange |
| `braid-vnt` | Pass / 6 tests | `embed`: pass / 7 tests, plus the ignored legacy relay test run separately and passed |
| `braid-zt` | Pass / 6 tests | `libzt`: pass / 6 tests, including staged native initialization and bind |

Default and feature `--self-test` invocations passed. The checked-in protocol tests use the shared RPC/IPC types on the Core side and spawn real child processes. They cover start/status/peers/stop, notifications, control EOF, NDJSON errors and line limits, IPv4 and IPv6 mock addresses, empty and maximum-size payloads, and silent drops of bad tokens, wrong source sockets, and malformed/oversized frames. A separate local harness using the actual `braid_core::transport::SidecarSupervisor` also passed status, peers, bidirectional `send_to`/`recv`, and stop for **each** binary in mock mode.

To rerun the feature suites from the repository root:

```sh
(cd crates/braid-et && cargo build --locked --features embed && cargo test --locked --features embed)
(cd crates/braid-vnt && cargo build --locked --features embed && cargo test --locked --features embed)
(cd crates/braid-zt && ./scripts/build-libzt.sh \
    && cargo build --locked --features libzt && cargo test --locked --features libzt \
    && target/debug/braid-zt --self-test)
# After building vnts v1.2.12:
(cd crates/braid-vnt && BRAID_TEST_VNTS_BIN=/absolute/path/to/vnts \
    cargo test --locked --features embed legacy_vnt_two -- --ignored --nocapture)
```

`start.params.driver_config` keys for live prototypes (credentials over control RPC only):

- **EasyTier `embed`:** `network_name`, `network_secret`, `ip` (IPv4 with prefix), `listeners` (transport URL array), optional `peers` (transport URL array) and `stun_servers` (empty array for local tests).
- **VNT `embed`:** `server` (numeric socket address for a 1.x server), `token`, `device_id`, `ip` (requested overlay IPv4 address), optional `password` and `stun_servers`.
- **ZeroTier `libzt` (Unix):** `network_id` (16 hex digits) and the RPC `state_dir` for identity. An authorized network must assign IPv4. The component must ship `libzt.dylib` (macOS) or `libzt.so` (Linux) next to the executable. Without the library, the feature still builds and mock still works; `--self-test` explicitly reports that the engine was not tested.
- All three use the RPC `listen_port` for the overlay UDP endpoint in live mode. `mock_loopback: true` bypasses all engine startup; override its loopback underlay with `mock_bind_addr`, or pass `listen_port: 0` for an ephemeral port.

Live adapters are IPv4/UDP-only. `peers` currently returns an empty list: the prototypes do not discover Braid application ports or publish live path/RTT changes. `status` reports the active local bridge, not end-to-end reachability; EasyTier peer convergence can follow `ready`. WAN operation, 2.x VNT mappings, ZeroTier network UDP delivery, remote identity pinning, native Windows behavior, and TCP fallback are outside the evidence above.
