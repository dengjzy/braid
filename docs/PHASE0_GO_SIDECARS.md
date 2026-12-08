# Phase 0: Go sidecars

`braid-ts` and `braid-nb` are independent Go modules. They pin different gVisor
and WireGuard versions, and share no build-time module. The common protocol and
mock tests are mirrored in the two directories; keep those files in sync when
changing the protocol. `SIDECAR_PROTOCOL.md` is the wire-format authority.

## Pinned engines and APIs

| Sidecar | Engine module | Go directive | User-space UDP |
| --- | --- | --- | --- |
| `braid-ts` | `tailscale.com v1.106.4` | `1.27.4` | `tsnet.Server.Up(ctx)` with the default fake TUN and gVisor, then `Server.ListenPacket("udp", "<overlay-IP>:<port>")`. |
| `braid-nb` | `github.com/netbirdio/netbird v0.85.0` | `1.26.0` | `embed.New(embed.Options{NoUserspace: false, ...})`, `Client.Start(ctx)`, then `Client.ListenUDP(":<port>")`. `Client.Dial` and `DialContext` exist, but `PacketConn.WriteTo` on the listening socket preserves the advertised source port. |

- **Tailscale:** `ListenPacket` in this pin rejects a bare `:port`; the adapter
  binds each assigned Tailscale address explicitly, using the same port for IPv4
  and IPv6. `start` and `status` advertise IPv4 if available. `LocalClient().Status(ctx)`
  supplies backend state, hostname, node IPs, and online state. `CurAddr` means
  direct; `PeerRelay` or an active peer with DERP and no direct endpoint means
  relay. An idle peer's `Relay` field can just mean its home DERP, so that alone
  is `unknown`. This API does not provide per-peer RTT.
- **NetBird:** `go doc` and the pinned source confirm that `ListenUDP` ignores
  the host part and binds the engine's primary overlay address (normally IPv4).
  It does not expose a second-family or wildcard listener; the adapter only
  advertises peers on the listener's family. IPv6 IPC framing and IPv6 mock
  forwarding still work. `Client.Status()` gives management and signal state,
  FQDN, connection state, `Relayed`, and `Latency`. The adapter reports path and
  nonzero RTT for connected peers, and `unknown` path for disconnected peers.
  These fields do not identify the path taken by each individual packet.
- **NetBird module replacements:** A plain `go get` could not resolve
  `github.com/cloudflare/circl/kem/mceliece/mceliece460896`. Go does not inherit
  replacements from dependencies, so `braid-nb/go.mod` repeats the upstream
  replacements for CIRCL (`codeberg.org/cunicu/circl` at
  `v0.0.0-20230801113412-fec58fc7b5f6`) and easyjson
  (`github.com/netbirdio/easyjson v0.9.0`). No local fork or vendored engine is
  required.

## Configuration and runtime behavior

- Send credentials only in `start.params.driver_config`. Tailscale accepts
  `auth_key` **or** `auth_key_file`, with optional `control_url` and `ephemeral`.
  `state_dir` is the `tsnet.Server.Dir`; a registered identity can be reused
  without an auth key. The default tsnet build can use its upstream log upload;
  sidecar JSON-RPC does not forward raw engine logs or authentication URLs.
- NetBird accepts `setup_key` **or** `setup_key_file`, with optional
  `management_url`. It stores its identity/config in `state_dir/netbird.json`
  and directs the upstream state file to `state_dir/netbird-state.json`. This pin
  requires a credential in `embed.New` even with an existing config. Supply a
  setup key on each start; upstream attempts login with the existing identity
  before using the setup key for registration. The initial authentication retry
  in `Client.Start` uses its own context and can outlast the sidecar's 25 s
  startup deadline; the process supervisor can terminate it if startup stalls.
- For credential-free testing, use `{"mock_loopback":true}`. The mock underlay
  defaults to `127.0.0.1:0`; set `mock_bind_addr` to `[::1]:0` for IPv6. In mock
  mode `start.listen_port` in the **result** is the port actually allocated by
  the socket, not the requested overlay port. `peers` returns `[]` because the
  mock has no discovery service. The core-facing IPC socket stays on IPv4
  loopback regardless of underlay family.
- Peer ports in real mode use the local Braid listen port as the default; the
  engine status APIs do not advertise another node's Braid port. Online/peer/path
  change notifications are based on live RPC queries and a 5 s status poll.
  `FLAG_RELAY_PATH` is a hint from the most recent peer snapshot, not packet
  metadata. Neither sidecar implements Braid TCP fallback. If the listener fails
  or the engine changes its bound overlay address, restart the sidecar.

## Verification (2026-12-08)

Host: Apple M3, macOS 15.7.7 (`darwin/arm64`), Go `1.27.4`, native CGO enabled.
Default Go build flags, unstripped binaries. Wall times are single samples;
empty-cache builds used a fresh `GOCACHE` with dependencies already downloaded
and ran alongside other builds. Warm times are the final build runs with the
normal dependency cache.

| Binary (relative to module root) | Bytes | Empty-cache build | Warm build |
| --- | ---: | ---: | ---: |
| `bin/braid-ts` | 31,056,402 | 175.23 s | 4.99 s |
| `bin/braid-nb` | 48,722,866 | 110.97 s | 10.81 s |

Reproduce from each module directory (set `name` to the module directory name):

```sh
name=$(basename "$PWD")
go test ./...
mkdir -p bin
/usr/bin/time -p go build -o "bin/$name" .
wc -c "bin/$name"
"./bin/$name" --self-test
```

Native test output:

```text
ok  	braid-ts	0.540s
ok  	braid-nb	0.671s
```

Both suites passed the control lifecycle, EOF shutdown, notification transitions,
1 MiB NDJSON limit, exact IPv4/IPv6 framing, malformed IPC rejection, and
bidirectional IPv4/IPv6 forwarding between separate mock sidecar processes with
distinct IPC tokens. Both `go mod verify` runs passed. Both Windows/amd64
executables and test binaries cross-compiled with `CGO_ENABLED=0`; Named Pipe
operation was not run on Windows.

Native `--self-test` output (no cloud login or control socket):

```json
{"driver":"tailscale","version":"0.1.0","engine_version":"v1.106.4","capabilities":{"udp":true,"tcp_fallback":false,"userspace_no_tun":true}}
{"driver":"netbird","version":"0.1.0","engine_version":"v0.85.0","capabilities":{"udp":true,"tcp_fallback":false,"userspace_no_tun":true}}
```

Engine API wiring was verified by inspection and compilation. The mock tests used
Go test processes as the core; they did not run the Rust supervisor or connect to
real Tailscale/NetBird accounts. Live login, reconnect behavior, relay latency,
and sustained throughput remain to be measured.
