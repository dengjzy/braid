# Braid Exit Node (Loop-Free macOS + Linux) & Infinite Canvas Topology Spec

## 1. Goals

1. **Loop-Free Exit Node (`mac` / `dell` -> `ubuntu`)**:
   - Allow any node (primarily Linux `ubuntu`) to advertise itself as an Exit Node (`exit_node.advertise = true`).
   - Broadcast Exit Node capability across the mesh via encrypted `FrameType::Control` frames (`ControlMessage::ExitCap`), reusing the existing Ed25519-signed serverless gossip in `crates/braid-core/src/sync.rs`.
   - Allow any client node (`mac` on macOS, `dell` on Linux) to route all outbound internet traffic through a chosen advertising Exit Node (`exit_node.use_node = Some("ubuntu")`), with **live runtime toggling (no daemon restart)** via `POST /api/exit-node`.
   - Support **two complementary client modes** (`exit_node.mode = "tun" | "proxy"`):
     - **`tun` (L3 Full-Tunnel)**: Transparent OS-level full-tunnel through `braid0` / `utun`, with **multi-layer loop-free guarantees** on both **macOS** and **Linux**.
     - **`proxy` (Built-in Encrypted SOCKS5 + HTTP CONNECT)**: The client forwards application proxy requests from its loopback listener over Braid's encrypted mesh to the exit node's overlay listener. The exit node's overlay port defaults to 7736. The client listener is also available in `tun` mode when `local_proxy_listen` is configured.
2. **Infinite Canvas Topology (`webui/src/Topology.tsx`)**:
   - Upgrade the V2+V3 fusion topology canvas into a true **infinite interactive SVG canvas** (pan, cursor-centered zoom `0.35x`–`2.5x`, free node dragging with `localStorage` persistence, multi-node smart layout with tag clustering for `> 4` nodes, minimap, fullscreen mode, fit/reset/auto-layout controls) while staying 100% offline in `crates/braid-core/src/webui_page.html`.
   - Display Exit Node badges (`EXIT`), active Exit Node flow path (`dell ══▶ ubuntu ══▶ Internet`), and 1-click Exit Node switching in both the Overview and Settings UI, preserving natural zero-AI-flavor Chinese/English terminology (zero "对端"!).

---

## 2. Exact Configuration Schema (`crates/braid-core/src/config.rs`)

Add optional `exit_node: ExitNodeConfig` to `BraidConfig` (`#[serde(default)]`, 100% backward compatible):

```rust
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ExitMode {
    #[default]
    Tun,
    Proxy,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ExitNodeConfig {
    /// Advertise this node as an internet Exit Node for other authenticated mesh nodes.
    pub advertise: bool,
    /// Optional target peer name to route outbound traffic through.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_node: Option<String>,
    /// Client routing mode: "tun" (L3 transparent full-tunnel) or "proxy" (local SOCKS5/HTTP only).
    pub mode: ExitMode,
    /// When `mode == Tun`, keep RFC1918 / local LAN subnets direct instead of sending to Exit Node.
    pub allow_lan: bool,
    /// Port on the overlay IP for the Exit Node's built-in SOCKS5/HTTP proxy server (default 7736).
    pub exit_proxy_port: u16,
    /// Preferred local loopback listen address (default 127.0.0.1:7736).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_proxy_listen: Option<SocketAddr>,
}
```

Defaults:
- `advertise: false`
- `use_node: None`
- `mode: ExitMode::Tun`
- `allow_lan: true`
- `exit_proxy_port: 7736`
- `local_proxy_listen: Some("127.0.0.1:7736")`

Validation invariants in `BraidConfig::validate()`:
- **Role mutual exclusion**: `!(self.exit_node.advertise && self.exit_node.use_node.is_some())` — an advertising Exit Node CANNOT simultaneously select another Exit Node (prevents A -> B -> A loops).
- If `use_node` is `Some(name)`: `name` must not equal `self.node` and must exist in `self.peers`.

Add `ExitNodeEdit` & `BraidConfig::apply_exit_node_edit(path, &ExitNodeEdit)` for atomic YAML persistence.

---

## 3. Encrypted Gossip Extension (`crates/braid-core/src/sync.rs`)

Extend `ControlMessage` (backward compatible, tagged `snake_case`):
```rust
pub enum ControlMessage {
    MetaUpdate(SignedMeta),
    PeerAnnounce(SignedPeer),
    ExitCap(SignedExitCap),
    SyncReq,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignedExitCap {
    pub node_pubkey: String,
    pub advertise: bool,
    pub exit_proxy_port: u16,
    pub updated_ms: u64,
    pub signature: String,
}
```
- Domain-separated transcript `b"braid-exit-v1\0"`.
- Must be signed directly by `node_pubkey` itself (self-signed capability: only a node itself can advertise or revoke its own Exit Node capability!).
- LWW ordered by `updated_ms`.
- Re-gossiped across the mesh on change and included in `send_full_sync`.

---

## 4. Loop-Free Data Plane & OS Routing (`crates/braid-core/src/engine.rs`, `exit_node.rs`, `exit_proxy.rs`, `transport.rs`)

### 4.1 Data-Plane Loop & Security Guardrails (`engine.rs`)
1. **Outbound (`EngineActor::outbound`)**:
   - Parse IPv4 packet (`classify_ipv4_packet`), verify `summary.src == self.config.overlay.ip` (for local host packets) OR when `self.config.exit_node.advertise` is true and `summary.dst` is a known peer's `overlay_ip` (return packets from internet NAT arriving via `braid0` destined back to client `10.173.0.10`!).
   - **Routing order**:
     1. If `self.overlay_peers.get(&summary.dst)` matches a peer -> send directly to that peer (normal mesh traffic, OR exit-node returning internet traffic back to client `10.173.0.10`!).
     2. Else if `!self.config.exit_node.advertise` AND `self.config.exit_node.use_node` is `Some(exit_peer)` AND `self.config.exit_node.mode == ExitMode::Tun`:
        - **Loop Guard**:
          - Drop if `summary.dst.is_loopback() || summary.dst.is_multicast() || summary.dst.is_broadcast() || summary.dst.is_link_local()`.
          - Drop if `self.config.exit_node.allow_lan` and `is_private_lan(summary.dst)` (RFC1918 `10/8`, `172.16/12`, `192.168/16`, CGNAT `100.64/10` — unless inside `overlay.cidr`, already handled above).
          - **Underlay Endpoint Guard**: Never forward packets whose `summary.dst` matches any active peer underlay/direct IPv4 endpoint in `self.peers`!
          - Drop if IPv4 TTL <= 1.
        - Send encrypted `FrameType::Data` to `exit_peer` using Braid's full multi-channel `router.plan(&exit_peer, class, ...)`!
2. **Inbound (`EngineActor::inbound` `FrameType::Data`)**:
   - Case A (Normal peer-to-peer mesh packet): `ip.src == peer.ip && ip.dst == self.config.overlay.ip` -> deliver to `tun_tx`.
   - Case B (Exit Node receiving client internet-bound packet): `self.config.exit_node.advertise` is true AND `ip.src == peer.ip` AND `!self.config.overlay.cidr.contains(&ip.dst)` AND `!ip.dst.is_loopback() && !ip.dst.is_multicast() && !ip.dst.is_link_local()` AND IPv4 `ttl > 1` -> deliver to `tun_tx` (Linux kernel `ip_forward` + `nftables` `oif != braid0` NATs it to the internet and returns responses to `braid0`!).
   - Case C (Client receiving internet return packet from active Exit Node): `!self.config.exit_node.advertise` AND `self.config.exit_node.use_node.as_deref() == Some(name.as_str())` AND `self.config.exit_node.mode == ExitMode::Tun` AND `ip.dst == self.config.overlay.ip` AND `!self.config.overlay.cidr.contains(&ip.src)` -> deliver to `tun_tx`!
   - All other packets -> dropped silently.

### 4.2 Underlay Socket Loop Immunity (`transport.rs` & `exit_node.rs`)
1. **`DirectTransport` (`transport.rs`)**:
   - On **Linux**: apply `SO_MARK` (`BRAID_FWMARK = 0x52a1d`, best-effort so non-root tests still succeed without `CAP_NET_ADMIN`) on the `DirectTransport` UDP socket.
   - On **macOS**: expose `DirectTransport::bind_to_interface(if_index: u32)` using `libc::setsockopt` with `IP_BOUND_IF` (and `IPV6_BOUND_IF` for dual-stack IPv6) so direct UDP packets are kernel-pinned to the physical default interface (e.g. `en0`) and **100% bypass `utun`**.
2. **Sidecar Process Marking / Isolation**:
   - **Linux**: When `braid` runs under systemd/root with `exit_node.mode == Tun` and `use_node.is_some()`:
     - Dedicated `nftables` table `table inet braid_client` (created & deleted atomically, never touching user/Docker tables!):
       - Reads `/proc/self/cgroup` to detect our cgroupv2 path (or falls back to `SO_MARK` + `meta skgid` if a dedicated gid is used) and marks ALL outbound packets from `braid` + all 4 spawned sidecar child processes with `meta mark set 0x52a1d`!
     - `ip rule` policy routing:
       - `pref 5000 fwmark 0x52a1d lookup main` (Braid + ALL 4 sidecars ALWAYS use the physical `main` routing table — independent of destination IPs!)
       - `pref 5100 to <overlay_cidr> lookup main`
       - Optional `allow_lan`: `pref 5150` bypass rules for `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `100.64.0.0/10` -> `main`
       - `pref 5200 from all lookup 51820` where `table 51820` has `default dev <tun_name>`!
     - Never deletes the host's default route in `main`! Teardown / `Drop` removes `ip rule`s, flushes `table 51820`, and deletes `table inet braid_client`.
   - **macOS (`exit_node.rs` `#[cfg(target_os = "macos")]`)**:
     - Detect active physical default interface & gateway (`route -n get default` / `netstat -rn -f inet`), ignoring `utun*`.
     - Bind `DirectTransport` to that physical interface index via `IP_BOUND_IF` / `IPV6_BOUND_IF`.
     - Install `pf` anchor `com.braid.exit` (when running as root with a non-zero dedicated group or `user` / fallback):
       - Pin `braid` & sidecar traffic via `route-to (<phys_if> <phys_gw>)` + `nat on <phys_if> from <overlay_ip> -> (<phys_if>)`, AND install explicit `-host` bypass routes to `<phys_gw>` for all known direct peer IPv4 addresses and RFC1918 LAN subnets (when `allow_lan` is true).
     - Install **dual `/1` routes** (`route -n add -net 0.0.0.0/1 -interface <utun>` and `route -n add -net 128.0.0.0/1 -interface <utun>`), NEVER deleting the physical default route!
     - Monitor default physical interface changes periodically (every 3s while active) so switching Wi-Fi/Ethernet updates `IP_BOUND_IF` + bypass routes cleanly.
     - On `Drop` / disable / exit: remove the two `/1` routes, remove installed host/LAN bypass routes, flush `pf` anchor `com.braid.exit`, and unbind `DirectTransport` (`IP_BOUND_IF = 0`).
   - **Linux Exit Node Server (`ubuntu`, `advertise == true`)**:
     - Enable `/proc/sys/net/ipv4/ip_forward` = `1` (remembering prior value to restore if we flipped it).
     - Create isolated `nft table inet braid_exit`:
       - `chain postrouting { type nat hook postrouting priority srcnat; policy accept; iifname "<tun>" oifname != "<tun>" ip saddr <cidr> masquerade; }`
       - `chain forward { type filter hook forward priority filter; policy accept; iifname "<tun>" oifname != "<tun>" ip saddr <cidr> accept; iifname != "<tun>" oifname "<tun>" ip daddr <cidr> ct state established,related accept; }`
     - Notice `oifname != "<tun>"`: enforces at kernel netfilter level that forwarded exit packets can NEVER re-enter `braid0`!
     - Clean `Drop` / disable removes `table inet braid_exit`.
   - **Graceful degraded behavior in tests / `--no-tun` / unprivileged runs**:
     - If `no_tun` or `EngineOptions::tun_name` is `None` (unit/integration tests), OS route/nft/pf mutation is cleanly skipped while the entire data-plane forwarding, signed gossip, role validation, and proxy logic still execute and are fully tested!
     - Surface real runtime OS routing status (`os_route_active: bool`, `os_route_error: Option<String>`) in `GET /api/status` so the UI immediately tells the user if root/nft/pf failed instead of silently pretending it's active!

### 4.3 Built-in Encrypted Exit Proxy (`crates/braid-core/src/exit_proxy.rs`)
- Pure async Tokio TCP server (zero new crate dependencies!):
  - **Exit Server (runs on Exit Node when `advertise == true`)**:
    - Binds `<overlay_ip>:<exit_proxy_port>` (default `10.173.0.x:7736`) — reachable ONLY over Braid's encrypted TUN/mesh!
    - Supports **HTTP `CONNECT host:port`** (HTTPS/TCP tunneling), **plain HTTP proxy**, AND **SOCKS5 (`0x05`, no-auth, `CONNECT` IPv4/Domain/IPv6)**!
    - Rejects connections whose peer IP is not inside `overlay.cidr` (defense-in-depth).
    - Prevents SSRF/loop: refuses connecting back to `overlay.cidr` if undesired or loops to itself.
  - **Client Local Forwarder (runs on client when `use_node.is_some()` and `local_proxy_listen.is_some()`)**:
    - Tries the configured loopback address (default `127.0.0.1:7736`). If the port is in use, the OS assigns a free port on the same address. The forwarder keeps that port for the lifetime of the listener.
    - Transparently pipes every accepted TCP connection to `<active_exit_node_overlay_ip>:<exit_node_proxy_port>` over Braid's encrypted 5-channel mesh!
    - Switching `use_node` live immediately switches new proxy connections to the newly chosen Exit Node with zero restart!

---

## 5. WebUI HTTP API Contract (`crates/braid-core/src/webui.rs`)

1. **`GET /api/status`** adds:
   ```json
   {
     "node": "dell",
     "overlay_ip": "10.173.0.20",
     "note": "...",
     "tags": ["..."],
     "meta_updated_ms": 1765000000000,
     "exit_node": {
       "advertise": false,
       "use_node": "ubuntu",
       "mode": "tun",
       "allow_lan": true,
       "exit_proxy_port": 7736,
       "local_proxy_listen": "127.0.0.1:7736",
       "local_proxy_bound": "127.0.0.1:50123",
       "os_route_active": true,
       "os_route_error": null,
       "proxy_active": true
     },
     "peers": {
       "ubuntu": {
         "ip": "10.173.0.30",
         "note": "...",
         "tags": ["..."],
         "meta_updated_ms": 1765000000000,
         "can_exit": true,
         "exit_proxy_port": 7736,
         "session_ids": [1, 2],
         "links": [...]
       }
     }
   }
   ```
   Applications can read `exit_node.local_proxy_bound` for the actual loopback address while the client forwarder is listening. `local_proxy_listen` holds the configured preference.
2. **`GET /api/config`** adds:
   - `exit_node: { advertise, use_node, mode, allow_lan, exit_proxy_port, local_proxy_listen }`
   - Live exit-node switches do NOT flag `restart_required: true`!
3. **`POST /api/exit-node`** (live runtime + YAML persistence, no restart required!):
   - Body (all fields optional):
     ```json
     {
       "advertise": false,
       "use_node": "ubuntu",
       "clear_use_node": false,
       "mode": "tun",
       "allow_lan": true,
       "exit_proxy_port": 7736,
       "local_proxy_listen": "127.0.0.1:7736"
     }
     ```
   - Validates mutual exclusion (`advertise` vs `use_node`), validates target exists (and warns/rejects if target is not advertising exit capability unless forced? Reject with `400` if target peer does not exist; allow selecting a peer even if briefly offline, or reject if `!can_exit` -> better: reject with clear error `"node <name> is not advertising exit node capability"` unless already configured, OR check live `can_exit` with clear message!). Let's require target peer exists and has `can_exit == true` (when `status` knows it) so users can't accidentally route all traffic into a black hole!
   - Applies live to `EngineActor` + OS router + Exit Proxy + persists to `braid.yaml` + broadcasts `ControlMessage::ExitCap` if `advertise` changed!
   - Returns `{ "ok": true, "restart_required": false, "exit_node": { ... } }`.

---

## 6. Frontend Requirements: Infinite Canvas Topology + Exit Node UI (`webui/src/`)

Keep the exact **V2 Dark Matte Instrument × V3 Warm Stone Paper Instrument** aesthetic, zero `"对端"`, zero AI-flavored copy, 100% offline bundle, and full Agent Bridge + WebMCP compatibility!

### 6.1 Infinite Canvas Topology (`webui/src/Topology.tsx` + `webui/src/views.css`)
- **Viewport Pan & Zoom**:
  - Wrap topology graph inside `<g transform="translate(tx, ty) scale(zoom)">`.
  - Drag empty canvas background to pan (`pointerdown`/`pointermove`/`pointerup` with `setPointerCapture`).
  - Mouse wheel / trackpad pinch zooms smoothly centered on cursor (`0.35` to `2.5` scale), keeping dot-matrix grid aligned via CSS `background-position` & `background-size`!
  - Toolbar controls (crisp monochrome instrument buttons in top bar of canvas):
    - Zoom out (`-`), zoom readout (`100%`), zoom in (`+`), **`适应画布`** (`Fit`), **`自动排布`** (resets saved drag offsets), **`全屏`** (expands canvas to viewport height `calc(100dvh - 84px)` with `Esc` to exit), and **`收起拓扑`**.
- **Draggable Nodes + Persisted Layout**:
  - Drag any node box (local hub or remote node) freely on the infinite canvas; threshold `5px` distinguishes click (select/focus) from drag (reposition).
  - Persist custom coordinates per node name in `localStorage` (`braid-topo-layout-v1`).
- **Smart Multi-Node Auto-Layout**:
  - `<= 4` remote nodes: keep the clean left-hub / right-stack braided layout.
  - `> 4` remote nodes: automatically arrange in a **radial / tag-clustered layout** around the centered local hub, grouping nodes sharing the same primary `#tag` into neat clusters with subtle dashed cluster frames and tag headers!
  - When `> 5` nodes, dim non-focused candidate strands (showing clean primary lines for all, full multi-strand braid for focused/hovered node) so 20+ nodes stay clean and legible.
- **Minimap**:
  - Compact bottom-right SVG minimap (`148×92px`) shown when `nodes.length > 4` or `zoom !== 1` or panned, displaying live node dots and current viewport rectangle (click minimap to pan!).
- **Exit Node Visualization on Topology**:
  - Nodes with `can_exit === true` display a crisp `EXIT` hardware badge on their topology card.
  - When `status.exit_node.use_node === name`:
    - Highlight the active exit link with a distinct vermilion/amber egress indicator, AND render a compact **`Internet / 出口`** terminal pill connected to the right of the active Exit Node (`dell ══▶ ubuntu ══▶ Internet`), showing mode (`L3 全局` or `代理 127.0.0.1:7736`)!
  - When local node has `advertise === true`, show `EXIT 出口中` badge on the local hub card!

### 6.2 Exit Node Controls (Zero Clutter, 1-Click Ergonomics)
- **Top Status Banner / Quick Indicator** (in Overview right above/below topology or inside the filter bar when an Exit Node is active):
  - Compact inline instrument bar when `use_node` is active:
    - `● 出口节点：ubuntu (10.173.0.30) · L3 全局` (or `代理 127.0.0.1:7736`) + mode toggle (`L3 全局` / `仅代理`) + `断开出口` button + error badge if `os_route_error` is non-null!
- **Per-Node Instrument Card (`Views.tsx`)**:
  - If `peer.can_exit` is true: show crisp `EXIT` tag next to hostname and a 1-click **`设为出口` / `取消出口`** button (with `data-agent-confirm` for Agent Bridge safety!).
- **Settings -> `本机网络` (`Settings.tsx`)**:
  - Clean **出口节点（Exit Node）** section:
    - Toggle: **`开放本机作为出口节点`** (`advertise`, disabled if `use_node` is active, with clear explanation).
    - Select: **`出口节点`** (`不使用` + all peers advertising `can_exit`).
    - Segmented control: **`出口模式`** (`L3 全局` / `仅本地代理`).
    - Toggle: **`允许局域网直连`** (`allow_lan`).
    - Display and copy the bound local proxy address for Clash, Surge, browsers or `HTTP_PROXY`. Show the configured address when the listener is stopped or using a daemon that predates `local_proxy_bound`.

---

## 7. Verification Criteria

1. **Rust (`cargo test -p braid-core && cargo clippy -p braid-core -p braid-cli --all-targets -- -D warnings`)**:
   - Existing 39 tests stay green.
   - New tests in `crates/braid-core/tests/exit_node.rs`:
     - `SignedExitCap` sign/verify + tamper rejection + gossip propagation from `ubuntu` to `dell` / `mac`.
     - Role mutual exclusion (`advertise && use_node` rejected).
     - Data-plane L3 Exit Node forwarding test (2 real `BraidEngine` instances with `ChannelPacketDevice`: client sends IPv4 packet destined to `1.1.1.1` -> arrives on exit node TUN; exit node sends return packet `1.1.1.1 -> client_ip` -> arrives on client TUN; underlay endpoint IP & RFC1918 when `allow_lan=true` & `TTL<=1` are strictly blocked from looping!).
     - Built-in SOCKS5 + HTTP CONNECT proxy round-trip test over loopback!
     - `POST /api/exit-node` WebUI API test (toggle advertise / use_node / mode / allow_lan without flagging `restart_required`).
2. **Frontend (`pnpm --dir webui typecheck && pnpm --dir webui test && pnpm --dir webui build`)**:
   - Zero TS errors, all Vitest tests pass (including new tests for Infinite Canvas zoom/pan/fit/reset controls & Exit Node selection/gating & Agent Bridge confirmation).
   - `impeccable detect` returns `[]` (0 findings).
   - Offline audit on `crates/braid-core/src/webui_page.html` confirms `0` external URLs.
   - Zero occurrences of `"对端"` or AI-flavored copy in `webui/src/`.
3. **Release & Live Playwright Verification**:
   - `cargo build --release -p braid-cli` succeeds cleanly.
   - Real-cluster Playwright verification across Dark Matte, Warm Stone, Infinite Canvas pan/zoom/drag/fullscreen/10-node cluster simulation, Exit Node badge & switching, Settings Exit Node controls, and Mobile 390×844 — zero console/page/HTTP errors, zero overlaps, zero horizontal overflow.
