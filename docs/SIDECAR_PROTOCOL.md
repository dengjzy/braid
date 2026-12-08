# Braid Sidecar & Wire Protocol Specification (v1)

This document is the single source of truth shared between the Rust core (`braid-proto`, `braid-core`), Rust sidecars (`braid-et`, `braid-vnt`, `braid-zt`), and Go sidecars (`braid-ts`, `braid-nb`).

---

## 1. Sidecar Process Launch & Control Plane

### 1.1 Command-Line Invocation

Every sidecar binary MUST accept:

```text
braid-<driver> --control-sock <path> [--self-test]
```

- Secrets and credentials MUST NOT be passed on argv; they are sent over the control socket in the `start` RPC.
- `--control-sock`:
  - On Linux / macOS: path to a Unix Domain Socket created and listened on by `braid` core BEFORE spawning the sidecar (inside a `0700` directory).
  - On Windows: Named Pipe path (`\\.\pipe\braid-...`) created by `braid` core BEFORE spawning the sidecar.
- The sidecar connects to `--control-sock` on startup and begins reading newline-delimited JSON (**NDJSON**, UTF-8, `\n`-terminated, max line 1 MiB).
- `--self-test`: optional CLI flag that validates embedded engine initialization / version info and exits `0` without connecting to a control socket.

### 1.2 Control Plane JSON-RPC Messages (NDJSON)

Messages follow JSON-RPC 2.0 conventions.

#### Request: `start` (Core -> Sidecar)

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "start",
  "params": {
    "node_name": "laptop",
    "state_dir": "/var/lib/braid/state/tailscale",
    "core_data_addr": "127.0.0.1:54321",
    "ipc_token_hex": "00112233445566778899aabbccddeeff",
    "listen_port": 7733,
    "driver_config": {}
  }
}
```

- `ipc_token_hex`: 32 lowercase hex characters representing the 16-byte random token required in every loopback UDP IPC datagram.
- `driver_config`: driver-specific JSON object.
- **Required test hook (`mock_loopback`)**: EVERY sidecar MUST support `"mock_loopback": true` (and optional `"mock_bind_addr": "127.0.0.1:0"`) in `driver_config`. In `mock_loopback` mode, the sidecar binds a real local UDP socket as its simulated underlay instead of connecting to external cloud networks, enabling full cross-process protocol & failover tests without live credentials.

Response:

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "result": {
    "driver": "tailscale",
    "version": "0.1.0",
    "sidecar_data_addr": "127.0.0.1:54322",
    "self_underlay_ip": "100.101.2.3",
    "listen_port": 7733,
    "capabilities": {
      "udp": true,
      "tcp_fallback": false,
      "userspace_no_tun": true
    }
  }
}
```

On failure, return standard JSON-RPC error:

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "error": { "code": -32000, "message": "human-readable error" }
}
```

#### Request: `status` (Core -> Sidecar)

Request params: `{}`.
Response result:

```json
{
  "online": true,
  "self_underlay_ip": "100.101.2.3",
  "sidecar_data_addr": "127.0.0.1:54322",
  "version": "0.1.0",
  "detail": "connected"
}
```

#### Request: `peers` (Core -> Sidecar)

Request params: `{}`.
Response result:

```json
{
  "peers": [
    {
      "underlay_ip": "100.101.2.4",
      "port": 7733,
      "hostname": "nas",
      "online": true,
      "path": "direct",
      "rtt_ms": 12.4
    }
  ]
}
```

- `path`: `"direct" | "relay" | "unknown"`
- `rtt_ms`: optional float64 (`null` or omitted if unknown)

#### Request: `stop` (Core -> Sidecar)

Request params: `{}`.
Response result: `{"ok": true}` followed by graceful exit `0`.

#### Notifications (Sidecar -> Core, no `id` field)

```json
{
  "jsonrpc": "2.0",
  "method": "event",
  "params": {
    "kind": "ready",
    "message": "tsnet up",
    "peers": []
  }
}
```

Allowed `kind` values: `"ready" | "online" | "offline" | "peer_changed" | "path_changed" | "error"`.

```json
{
  "jsonrpc": "2.0",
  "method": "log",
  "params": {
    "level": "info",
    "message": "listening on 100.101.2.3:7733"
  }
}
```

---

## 2. Sidecar Data Plane: Loopback UDP IPC Framing

Core binds `core_data_addr` (`127.0.0.1:<core_port>`). Sidecar binds `sidecar_data_addr` (`127.0.0.1:<sidecar_port>`).
All integers are **big-endian (network byte order)**.

```text
Offset   Size     Field           Description
0        16       ipc_token       Must equal the 16-byte token from `start.params.ipc_token_hex`; drop silently on mismatch
16       1        flags           Bitfield:
                                    0x01 = FLAG_TCP_FALLBACK (carried via TCP fallback instead of UDP)
                                    0x02 = FLAG_RELAY_PATH   (Sidecar->Core hint: received via relay)
                                    0xFC = reserved (0)
17       1        addr_family     0x04 = IPv4 (4 bytes follow), 0x06 = IPv6 (16 bytes follow)
18       4 or 16  underlay_ip     Core->Sidecar: destination underlay IP; Sidecar->Core: source underlay IP
22 or 34 2        underlay_port   u16 BE destination (Core->Sidecar) or source (Sidecar->Core) port
24 or 36 N        payload         Raw Braid Wire Frame bytes (0 <= N <= 1500)
```

- Minimum packet length: `24` bytes (IPv4) or `36` bytes (IPv6).
- Any datagram with invalid length, invalid `addr_family`, or non-matching `ipc_token` MUST be silently dropped.

---

## 3. Braid End-to-End Wire Protocol (v1)

All multi-byte integers are **big-endian**.
Byte 0 is `version_type`: upper nibble = protocol version (`0x1`), lower nibble = message type:

| `version_type` | Name | Description |
| :--- | :--- | :--- |
| `0x10` | `HandshakeInit` | Initiator -> Responder authenticated X25519 handshake init |
| `0x11` | `HandshakeResp` | Responder -> Initiator authenticated X25519 handshake response |
| `0x12` | `Data` | AEAD-encrypted raw IPv4 packet |
| `0x13` | `ProbeReq` | AEAD-encrypted active/idle link probe request |
| `0x14` | `ProbeResp` | AEAD-encrypted link probe echo |
| `0x15` | `Control` | AEAD-encrypted control / gossip message |

### 3.1 Handshake Frames & Glare Arbitration

#### `HandshakeInit` (`0x10`, exact size 149 bytes)

```text
Offset   Size  Field
0        1     version_type = 0x10
1        4     initiator_session_id (u32 BE, non-zero)
5        32    initiator_ed25519_pubkey
37       32    initiator_ephemeral_x25519_pubkey
69       8     timestamp_ms (u64 BE, Unix epoch ms; reject if |now - ts| > 60_000 ms)
77       8     handshake_nonce (random 8 bytes)
85       64    ed25519_signature over:
                 b"braid-hs-init-v1" || bytes[0..85] || responder_ed25519_pubkey
```

#### `HandshakeResp` (`0x11`, exact size 145 bytes)

```text
Offset   Size  Field
0        1     version_type = 0x11
1        4     responder_session_id (u32 BE, non-zero)
5        4     initiator_session_id (u32 BE, echoed)
9        32    responder_ed25519_pubkey
41       32    responder_ephemeral_x25519_pubkey
73       8     handshake_nonce (echoed from HandshakeInit)
81       64    ed25519_signature over:
                 b"braid-hs-resp-v1" || bytes[0..81] || initiator_ed25519_pubkey || initiator_ephemeral_x25519_pubkey
```

#### Key Derivation (HKDF-SHA256)

```text
shared = X25519(my_ephemeral_sk, peer_ephemeral_pk)
salt   = SHA256(handshake_nonce || initiator_ephemeral_x25519_pubkey || responder_ephemeral_x25519_pubkey)
prk    = HKDF-Extract(salt, shared)
key_i2r = HKDF-Expand(prk, b"braid-v1-i2r" || initiator_ed25519_pubkey || responder_ed25519_pubkey, 32)
key_r2i = HKDF-Expand(prk, b"braid-v1-r2i" || initiator_ed25519_pubkey || responder_ed25519_pubkey, 32)
```

- Initiator encrypts with `key_i2r` (using `responder_session_id` in frame header) and decrypts with `key_r2i` (expecting `initiator_session_id`).
- Responder encrypts with `key_r2i` (using `initiator_session_id` in frame header) and decrypts with `key_i2r` (expecting `responder_session_id`).
- Unknown Ed25519 public keys MUST be silently dropped.
- **Glare arbitration**: compare the 32-byte Ed25519 public keys lexicographically. The peer with the **larger** public key is the canonical Initiator. If the smaller-pubkey peer has an in-flight outbound `HandshakeInit` and receives a valid `HandshakeInit` from the larger-pubkey peer, it MUST drop its outbound attempt and reply with `HandshakeResp`.

### 3.2 Encrypted Frames (`0x12`, `0x13`, `0x14`, `0x15`, 32 bytes total overhead)

```text
Offset   Size  Field
0        1     version_type   (0x12 | 0x13 | 0x14 | 0x15)
1        4     session_id     u32 BE (receiver's session id)
5        3     link_epoch     u24 BE (sender link epoch, diagnostic)
8        8     seq            u64 BE (strictly monotonically increasing per session tx)
16       N     ciphertext     ChaCha20-Poly1305 ciphertext
16+N     16    aead_tag       Poly1305 16-byte authentication tag
```

- **Cipher**: IETF ChaCha20-Poly1305 (RFC 8439).
- **Nonce** (12 bytes): `[0x00, 0x00, 0x00, 0x00] || seq.to_be_bytes()`.
- **AAD** (16 bytes): `header[0..16]`.
- **Replay & Deduplication Window**: 2048-bit sliding bitmap per receiver session keyed by `seq` (per-session across ALL links so Top-2 duplicated frames with the same `seq` are silently deduplicated on arrival).

### 3.3 Probe Payloads (`ProbeReq` / `ProbeResp`, exact plaintext size 16 bytes)

```text
Offset   Size  Field
0        8     probe_seq       u64 BE (per-link probe counter)
8        8     sent_time_us    u64 BE (sender monotonic microseconds)
```

`ProbeResp` echoes the exact 16 bytes back over the same link so the sender computes exact per-link RTT and loss rate.
