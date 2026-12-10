# Lazy Channels Design & Implementation Spec (v2)

> **Status: opt-in (`lazy.mode: off` by default).** Machines that do not care about ~136 MB
> RSS keep every enabled channel resident with zero behavior change. Nodes that want lower
> memory, battery, or relay overhead can opt into `asymmetric`, `symmetric`, or standalone Go
> sidecar memory limits.

---

## 1. Why the v1 "sleep until all fail" design stalled

The v1 sketch kept only `Direct` (or one bootstrap channel) awake and tried to send a `WAKE`
frame only *after* every link to a peer was `Down`/`Suspect` for 5 s. That had three fatal
flaws:

1. **Bootstrap deadlock:** once the sole active channel dies, no `Up` link remains to carry
   `WAKE`.
2. **Loses Braid's core guarantee:** with only 1 channel running, Top-2 duplication for
   ICMP/TCP control/small interactive packets stops working, and every failover suffers cold
   sidecar startup (3–25 s).
3. **Stale path lock-in:** preferring whatever is already running means a node that fell back
   to a slow relay never discovers that a fast P2P channel recovered.

---

## 2. Architecture: Opt-In Multi-Mode Lazy Channels

Every policy is controlled by an optional top-level `lazy:` section in `braid.yaml`. Omitting
`lazy:` (or setting `mode: off`) preserves 100% of the existing resident behavior.

### 2.1 Operating modes (`lazy.mode`)

| Mode | Who uses it | Behavior |
| :--- | :--- | :--- |
| **`off`** (default) | NAS, desktops, 2 GB+ servers | All enabled sidecars stay running from boot to shutdown. Still honors independent Go memory diet settings (`go_mem_diet`) if enabled. |
| **`asymmetric`** | Laptops / light nodes talking to `off` (resident) peers | Single-ended Top-K selection, periodic/event re-probing, and local wake/sleep of sidecars. Remote Lazy Channels control messages are ignored. |
| **`symmetric`** | Small-RAM VPS mesh where both ends sleep sidecars | Full bilateral protocol over encrypted `FrameType::Control (0x15)`: `Wake`/`WakeAck`, deterministic `Lease`/`LeaseAck` arbitration, `ProbeSync`, proactive `K -> K-1` replacement, Silence-as-Signal Panic Window, and UTC Rendezvous Slots. |

### 2.2 Independent Go Sidecar Memory Diet

Two Go+gVisor sidecars (`braid-ts`, `braid-nb`) hold the majority of the ~136 MB idle RSS.
Even on `mode: off` nodes, operators can configure `lazy.go_mem_diet` (or explicit `go_gc` /
`go_mem_limit_mb`):

- When `go_mem_diet: true` (default `false` unless set), `SidecarSupervisor` injects defaults
  `GOGC=25` and `GOMEMLIMIT=32MiB` into `braid-ts` and `braid-nb` child environments (unless
  overridden by `go_gc` / `go_mem_limit_mb`).
- Explicitly setting `go_gc` or `go_mem_limit_mb` applies those values directly to Go sidecars
  (`DriverKind::Tailscale`, `DriverKind::Netbird`) regardless of `lazy.mode`.

### 2.3 Active Set Budget & Multi-Peer Selection

- **`Direct` never sleeps** and is **excluded** from the sidecar `top_k` budget (in-process
  UDP socket, ~0 extra memory).
- **`always_on: [DriverKind]`**: drivers pinned permanently awake by the operator.
- **`top_k` (default `2`, range `1..=5`)**: target number of distinct `Up` sidecar drivers per
  *active* peer (peers with traffic within `ACTIVE_WINDOW`, 5 min). Keeping `K >= 2` preserves
  Top-2 duplication and guarantees a surviving `Up` link exists to carry `WAKE` when one link
  fails.
- **`idle_peer_k` (default `1`, range `0..=5`)**: target `Up` sidecar drivers for *idle* peers (no data
  traffic for ≥ 5 min). Prevents multi-peer union explosion across domestic + overseas peers;
  immediately promotes back to `top_k` on the first outbound/inbound data packet.
- **`running_bonus_ms` (default `10.0`)**: cost discount subtracted when comparing an already
  running driver against a sleeping candidate during re-election / greedy set cover, preventing
  spawning a ~40 MB sidecar for a 2 ms RTT difference.
- **Reference-counted driver residency**: a driver stays running while **any** of the following
  holds:
  1. It is in `always_on`;
  2. It is in the local active Top-K set for any peer;
  3. Any peer holds an unexpired remote `Lease` on it (`symmetric` mode);
  4. An active periodic probe round, proactive wake, Panic Window, or UTC Rendezvous Slot
     needs it;
  5. Fewer than `sleep_grace` (default `60 s`) have elapsed since all reasons above
     cleared (prevents stop/start thrashing).

### 2.4 Periodic Re-Election (`probe_strategy`)

Freshly started sidecars initially route over relays (DERP / public EasyTier / NetBird relay)
and take 10–30 s of packet flow to punch NAT into P2P direct. Therefore:

- Each probed driver goes through two phases:
  1. **Warmup (`warmup`, default `20 s`)**: sidecar starts, handshakes, and actively sends
     `ProbeReq` frames to trigger NAT hole-punching. Latency/loss samples collected during
     warmup are **not** used for final ranking.
  2. **Steady measurement (`measure`, default `30 s`)**: steady-state `cost` (RTT EWMA,
     loss, jitter, relay penalty) is recorded and compared against the incumbent Top-K.
- Three strategies (`probe_strategy`):
  - **`staggered`** (default — `K+1` Challenger round-robin): keeps Top-K running and wakes
    **only 1 sleeping driver at a time**, testing it as a challenger against the worst incumbent
    before moving to the next sleeping driver. Starting and stopping processes count toward the
    `K + 1` budget. When independent residency reasons already require more than `K` sidecars,
    the probe may add at most one challenger to that required set.
  - **`parallel`**: wakes all configured sleeping drivers simultaneously in a single window
    (`warmup + measure`), ranks all of them together, then sleeps the losers. Faster on
    laptops and hosts with ample RAM. Set `parallel` at both ends for bilateral rounds with
    several sleeping challengers. A receiving node with a staggered budget only admits a
    request that fits its available challenger slot.
  - **`off`**: disables timed re-election; waking happens only on link degradation, panic,
    rendezvous, or manual `braid probe --all`. Manual probing uses the staggered strategy when
    timed probing is off.
- Default `probe_interval` is **`2h`** (`7200 s`) to avoid upstream control-plane churn or rate
  limiting (especially on Tailscale/NetBird). Re-election is also triggered manually via CLI/RPC
  `braid probe --all` (or `probe_all` admin RPC).
- In symmetric mode the lease leader schedules timed rounds. A node can schedule its own
  round for a peer that has no active lease, including an older resident peer.

### 2.5 Proactive Replacement & Outage Self-Healing

1. **Proactive replacement (`replace_after`, default `3 s`)**:
   - When a peer stays below its target `K` for `replace_after` and at least one link is
     still `Up`, the node wakes the highest-ranked eligible sleeping driver (from the last known
     steady-state score, falling back to `routing.prefer` / driver order) and in `symmetric`
     mode sends `Control::Wake` over the surviving `Up` link(s).
2. **Silence-as-Signal Panic Window (`panic_after` default `8 s`, `panic_duration`
   default `90 s`)**:
   - Solves the v1 deadlock when all active channels to a peer fail simultaneously.
   - When a previously reachable peer (`Up >= 1`) transitions to `0 Up` links for
     `panic_after`, **both ends independently observe the silence** and wake all sleeping
     configured drivers without needing any `WAKE` packet!
   - If the peer reconnects within `panic_duration_secs`, the node exits Panic and settles back
     to Top-K.
   - If the peer stays unreachable for `panic_duration_secs`, the node assumes the peer is
     powered off / offline, releases the extra sidecars back to sleep, and applies a panic
     cooldown (`panic_cooldown`, default `300 s`) so an offline peer does not keep all 5
     sidecars awake forever.
3. **UTC Deterministic Rendezvous Slot (`rendezvous_interval` default `1800 s`,
   `rendezvous_window` default `60 s`; an interval of `0` disables rendezvous)**:
   - Solves cold-boot islands (e.g., a laptop boots on a hotel network where the previous Top-2
     are both blocked, while the remote VPS already exited Panic hours ago).
   - Because Braid handshakes already assume wall-clock skew `< 60 s`
     (`HANDSHAKE_MAX_CLOCK_SKEW_MS`), any node in `symmetric` mode with at least one isolated
     (`0 Up`) peer wakes sleeping drivers whenever
     `unix_time_secs % rendezvous_interval < rendezvous_window`.
   - Both sides deterministically wake during the same 60 s UTC window and reconnect without any
     external server.

   Autonomous recovery requires at least one shared transport whose address is configured,
   discoverable, or still valid from an earlier session. `WakeAck` can introduce a new address
   while another link is available to carry it.

---

## 3. Configuration Schema (`braid.yaml`)

```yaml
lazy:
  mode: off                   # off (default) | asymmetric | symmetric
  top_k: 2                    # active-peer target Up links (excluding Direct, 1..=5)
  idle_peer_k: 1              # idle-peer target Up links (0..=5)
  always_on: []               # drivers pinned permanently running (e.g. [easytier])
  running_bonus_ms: 10.0      # preference discount for already-running drivers

  probe_strategy: staggered   # staggered (K+1) | parallel | off
  probe_interval: 2h          # supports s / m / h or integer seconds
  warmup: 20s                 # discard cold-start / relay warmup samples
  measure: 30s                # steady-state sampling window per round/challenger
  sleep_grace: 60s            # hold before stopping an unreferenced sidecar

  replace_after: 3s           # proactive wake delay when Up links < target K
  panic_after: 8s             # silence duration before autonomous Panic Window
  panic_duration: 90s         # max duration of a Panic Window
  panic_cooldown: 5m          # cooldown after an unresolved Panic Window

  rendezvous_interval: 30m    # UTC rendezvous slot period (0 disables)
  rendezvous_window: 60s      # UTC rendezvous slot duration

  go_mem_diet: false          # true -> GOGC=25, GOMEMLIMIT=32MiB on braid-ts/braid-nb
  go_gc: null                 # optional explicit GOGC override (e.g. 25)
  go_mem_limit_mb: null       # optional explicit GOMEMLIMIT MiB override (e.g. 32)
```

`lazy: { mode: asymmetric }` and `lazy: { mode: symmetric }` inherit the defaults above.
Duration values accept integer seconds and strings with an `s`, `m`, or `h` suffix. `warmup`
and `measure` can each be zero, provided their sum is positive. Timed probing requires a
positive `probe_interval`, and `rendezvous_window` must fit within a nonzero
`rendezvous_interval`.

---

## 4. Wire Protocol Extension (`FrameType::Control = 0x15`)

`FrameType::Control` (`0x15`) is already allocated in `braid-proto/src/wire.rs` and protected
by the existing AEAD session encryption and 2048-bit replay window. Payloads use a compact
versioned envelope (`CONTROL_VERSION = 0x01`, max encoded length `1024` bytes so it fits well
under MTU 1200):

```text
[version (1B = 0x01)] [kind (1B)] [UTF-8 JSON object (<= 1022B)]
```

Messages (carried inside `FrameType::Control`):

| Kind | Fields | Semantics |
| :--- | :--- | :--- |
| `0x01` `Wake` | `{ nonce: u64, drivers: [DriverId], reason: "proactive" \| "probe" \| "manual" }` | Ask peer to keep drivers awake for at least 45 seconds or `warmup + measure`, whichever is longer. Unacknowledged requests retry once per second during that window. |
| `0x02` `WakeAck` | `{ nonce: u64, driver: DriverId, addrs: [SocketAddr] }` | Sent once a requested driver comes online; recipient calls `adopt_path` so even drivers with empty `peers()` (EasyTier/VNT/ZeroTier) converge immediately. |
| `0x03` `Lease` | `{ epoch: u64, drivers: [DriverId], ttl_secs: u32 }` | Sent by the canonical peer leader (`glare_is_local_initiator`) to pin the agreed Top-K set. The lease lasts 60 seconds and renews every 25 seconds after acknowledgement. |
| `0x04` `LeaseAck` | `{ epoch: u64, drivers: [DriverId] }` | Confirms which requested drivers are available and pinned locally. |
| `0x05` `ProbeSync` | `{ nonce: u64, drivers: [DriverId], window_secs: u32 }` | Coordinates `staggered` (`K+1` challenger) or `parallel` probe rounds over the sender's `warmup + measure` window. Ready challengers reply with `WakeAck`. |

**Backwards compatibility:**
- Older Braid nodes ignore `FrameType::Control` (`_ => {}`).
- Unknown `version` or `kind` bytes MUST be silently ignored.
- `DriverId` is a JSON number with `0=Direct`, `1=Tailscale`, `2=NetBird`, `3=EasyTier`,
  `4=VNT`, and `5=ZeroTier`. Lazy residency and wake requests apply to sidecars.

---

## 5. Operator Controls

| Command | Admin RPC | Behavior |
| :--- | :--- | :--- |
| `braid probe [--all]` | `probe_all` with `{}` | Schedules a re-election using the selected probe strategy. |
| `braid wake <driver>` | `wake` with `{"driver":"vnt"}` | Starts the sidecar and pins it manually until `sleep` or restart. In symmetric mode, also requests a temporary wake on reachable peers. |
| `braid sleep <driver>` | `sleep` with `{"driver":"vnt"}` | Releases the manual pin and excludes the driver from ordinary local selection until `wake` or restart. `always_on` drivers cannot be put to sleep. |

These commands require `asymmetric` or `symmetric` mode. An existing remote lease or recovery
window can continue to hold a sidecar awake. `braid status` and `braid components` display
sleeping links and processes as `asleep`. `braid components --json` includes the lifecycle
state, residency reasons, and process RSS when Linux exposes `VmRSS`. The web panel serves
effective configuration at `/api/config`, lazy activity at `/api/status`, and process state
at `/api/components`.

---

## 6. Implementation by Crate

1. **`crates/braid-proto`**:
   - Add `control.rs` (exported from `lib.rs`) defining `ControlMessage`, `DriverId`,
     `WakeReason`, versioned encode/decode with 1024-byte cap, and unit tests.
2. **`crates/braid-core/src/config.rs`**:
   - Add `LazyConfig`, `LazyMode` (`Off`, `Asymmetric`, `Symmetric`), `ProbeStrategy`
     (`Staggered`, `Parallel`, `Off`), duration parsing (`s`, `m`, `h`, or bare seconds),
     validation bounds (`top_k` 1..=5, `idle_peer_k` <= 5, `warmup + measure > 0`, etc.), and
     `#[serde(default)] pub lazy: LazyConfig` on `BraidConfig`.
3. **`crates/braid-core/src/transport.rs`**:
   - Add `pub env: BTreeMap<String, String>` to `SidecarOptions` and pass `.envs(&options.env)`
     in `Launch::run` (enabling `GOGC` / `GOMEMLIMIT` injection for Go sidecars).
   - Ensure `SidecarSupervisor::stop()` cleanly stops and releases the child process and temp
     socket directory so drivers can be repeatedly spawned and stopped cleanly.
4. **`crates/braid-core/src/link_router.rs`**:
   - Add `LinkState::Sleeping` (serialized as `{"state": "sleeping"}`), plus
     `mark_sleeping(peer, link, now)` and `mark_waking(peer, link, now)` so sleeping links are
     distinct from broken `Down` links and never spam handshakes/probes while asleep.
   - Add `SwitchReason` variants or structured lazy lifecycle events (keep existing JSON fields
     compatible) and expose helper queries (`peer_is_active`, `up_link_count`, `link_cost`,
     `reset_metrics_for_probe`).
5. **`crates/braid-core/src/lazy.rs`** (new, pure deterministic state machine):
   - Encapsulates all lazy channel decisions with injectable `Instant` and `unix_secs`:
     - Driver residency planner (`LazyPlan::desired` combines `always_on`, local Top-K,
       remote leases, active probe round, panic windows, UTC rendezvous, and `sleep_grace`).
     - `staggered` (`K+1`) and `parallel` periodic re-election scheduler with warmup sample
       discard and steady-state scoring + `running_bonus_ms`.
     - Proactive `K -> K-1` replacement emitter (`Wake`).
     - Canonical-leader `Lease` emitter & receiver with TTL expiration.
     - Silence-as-Signal Panic Window + cooldown state machine.
     - UTC Rendezvous Slot evaluator.
     - `LazySnapshot` / `DriverLifecycle` (`Disabled`, `Sleeping`, `Starting`, `Running`,
       `Stopping`) for status/CLI/WebUI observability.
6. **`crates/braid-core/src/engine.rs`**:
   - Store all enabled sidecar `SidecarOptions` in `EngineActor` and manage running sidecars
     dynamically (`RunningSidecar` with per-driver `stop` watch channel and reader/poller task
     handles) instead of spawning everything permanently at boot when `lazy.mode != Off`.
   - When `lazy.mode == Off`, start all enabled sidecars immediately at boot (exact existing
     behavior), still injecting Go memory diet env vars if configured.
   - Wire `FrameType::Control` send/receive, `WakeAck` -> `adopt_path`, `LazyController::tick`
     in `EngineActor::tick`, and new `EngineHandle` methods (`trigger_probe_all`, `wake_driver`,
     `sleep_driver`, plus enriched `ComponentStatus` with `state`, `rss_bytes`, `pinned_by`).
7. **`crates/braid-core/src/admin.rs`, `webui.rs`, and `crates/braid-cli/src/main.rs`**:
   - Add admin RPC methods `probe_all` (manual re-election), `wake`, and `sleep`.
   - Add CLI commands `braid probe [--all]`, `braid wake <driver>`, `braid sleep <driver>`.
   - Update `braid status` and `braid components` formatting to display `asleep` / `starting` /
     `running` states and RSS cleanly.
   - Surface `lazy` state/config in `webui.rs` JSON API where applicable.
8. **Verification**:
   - Unit tests for `braid-proto::control`, `config::LazyConfig`, `link_router` sleeping state,
     and every state transition in `lazy.rs`.
   - End-to-end integration tests (`crates/braid-core/tests/lazy_channels.rs`) running real
     mock sidecar processes across two `BraidEngine` nodes verifying:
     1. `mode: off` keeps all sidecars resident (regression check);
     2. `asymmetric` keeps Top-2 and sleeps surplus sidecar (verifying child PID stops);
     3. `symmetric` coordinates Lease without split-brain, proactively wakes #3 over live link
        when #1 fails, and recovers from simultaneous full outage via Silence Panic Window;
     4. `staggered` challenger probe never exceeds `K + 1` concurrent sidecars;
     5. Go memory diet env vars (`GOGC`, `GOMEMLIMIT`) are propagated to `braid-ts` / `braid-nb`.
   - `cargo test --workspace` and `cargo clippy --workspace --all-targets` pass cleanly.
