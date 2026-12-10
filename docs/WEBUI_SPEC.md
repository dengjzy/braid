# Braid WebUI Refactor Specification (Plan B: React 19 + ui-sdk + Agent Bridge / WebMCP)

This specification defines the complete refactoring of Braid's local loopback WebUI (`127.0.0.1:7735`), splitting implementation cleanly across two parallel tracks:

- **Backend Track (`dsh`)**: Rust API completeness, config persistence bugfixes, proper HTTP semantics, and Rust integration tests.
- **Frontend Track (`pi`)**: React 19 + `@ui-sdk/react` + `@ui-sdk/core` + Agent Bridge & WebMCP, compiled into a single offline self-contained HTML artifact embedded into `braid`.

---

## 1. Architectural Constraints & Ownership

1. **100% Offline, Single-Binary Embedded Delivery**:
   - Braid is an overlay network daemon; users open `127.0.0.1:7735` when internet/VPN paths are broken.
   - **No external CDN scripts, stylesheets, or Google Fonts** may ever be loaded at runtime.
   - `webui/` builds via Vite + `vite-plugin-singlefile` into `crates/braid-core/src/webui_page.html`, which `crates/braid-core/src/webui.rs` embeds via `include_str!("webui_page.html")`.
   - Pure `cargo build` / `bundle/build.sh` MUST continue to succeed without requiring Node.js at Rust compile time (the built `webui_page.html` is committed).
2. **Strict File Ownership (Zero Conflict Parallelism)**:
   - **Backend (`dsh`) owns**:
     - `crates/braid-core/src/config.rs`
     - `crates/braid-core/src/ticket.rs`
     - `crates/braid-core/src/webui.rs`
     - `crates/braid-core/tests/webui_api.rs` (new)
     - Must NOT edit `webui/` or `crates/braid-core/src/webui_page.html`.
   - **Frontend (`pi`) owns**:
     - `webui/**` (new Vite + React 19 + TS workspace)
     - `crates/braid-core/src/webui_page.html` (generated build output)
     - `.gitignore` (ignore `webui/node_modules`, `webui/dist`)
     - `THIRD_PARTY_NOTICES.md` (add Apache-2.0 notice for `@ui-sdk/react` & `@ui-sdk/core`, MIT for React)
     - Must NOT edit `crates/braid-core/src/*.rs`.

---

## 2. Backend Contract (`crates/braid-core`)

### 2.1 Existing Bugs to Fix

1. **Stale `GET /api/config`**:
   - Currently `WebUi::start` caches `SettingsView` once at startup, so `GET /api/config` never reflects writes made by `POST /api/overlay`, `POST /api/credential`, `POST /api/join`, etc.
   - **Fix**: Store the startup `SettingsView` JSON (or canonical serialization) in `Panel` as `startup_config`, and on every `GET /api/config` reload `BraidConfig::load(&panel.config_path)` and rebuild `SettingsView`. Compute `restart_required: bool` as `current_view_without_runtime_flags != startup_view` (or also track a `dirty: AtomicBool` when any mutation succeeds, e.g. credential file content changed even though path stayed the same — use `dirty || current_view != startup_view`).
2. **Missing disabled drivers in `GET /api/config`**:
   - Currently `SettingsView::build` iterates `config.drivers.sidecars()` which filters out `enabled == false`.
   - **Fix**: Add `DriversConfig::all_sidecars(&self)` returning all 5 sidecars (`tailscale`, `netbird`, `easytier`, `vnt`, `zerotier`) regardless of `enabled`, and include all 6 drivers (`direct` + 5 sidecars) in `SettingsView.drivers`, along with each driver's structured config fields (`network_name`, `ip`, `peers`, `network_id`) in `options` (redacted).
3. **`POST /api/credential` does not link secret file in `braid.yaml`**:
   - Currently writing a secret when `auth_key_file`/`setup_key_file`/`secret_file`/`token_file` is `None` writes `secrets/<driver>.key` on disk, but `DriversConfig::driver_options()` only reads the file when the YAML `*_file` field is `Some(...)`.
   - **Fix**: When `POST /api/credential` writes a secret and the corresponding `*_file` field is unset in `braid.yaml`, also update `braid.yaml` to set the relative path `secrets/<driver>.key` under `drivers.<driver>.<field>`, validate with `BraidConfig::from_yaml`, and write atomically (0600 permissions).
4. **HTTP Status Codes & Request Size**:
   - `not_found()` MUST return `HTTP/1.1 404 Not Found` with JSON `{ "error": "not found" }` (currently returns `200 OK`!).
   - Malformed JSON / validation failures MUST return `HTTP/1.1 400 Bad Request` (`{ "error": "..." }`).
   - Peer public key conflict (`check_conflict`) MUST return `HTTP/1.1 409 Conflict`.
   - Missing resource (e.g. `DELETE /api/peers/<unknown>`, `POST /api/ping` for unknown peer) MUST return `HTTP/1.1 404 Not Found`.
   - Unsupervised restart (`POST /api/restart` when `!panel.managed`) MUST return `HTTP/1.1 409 Conflict` (or `400 Bad Request`) with `{ "error": "..." }`.
   - Increase `MAX_REQUEST_BYTES` from `8192` to `65536`.
   - Add `OPTIONS` / method mismatch handling returning `405 Method Not Allowed` where appropriate.
5. **Missing `split_dns` in `OverlayEdit`**:
   - Add `pub split_dns: Option<bool>` to `OverlayEdit` and persist it in `BraidConfig::apply_overlay_edit`.

### 2.2 Complete HTTP API Specification

All responses use `Cache-Control: no-store` and `Connection: close`. All JSON error responses have shape `{ "error": string }`.

#### Existing + Enhanced Read Endpoints
- `GET /` and `GET /index.html` -> `200 OK`, `text/html; charset=utf-8` (embedded `webui_page.html`).
- `GET /api/status` -> `200 OK`, `EngineStatus`:
  ```json
  {
    "node": "laptop",
    "overlay_ip": "10.173.0.20",
    "peers": {
      "nas": {
        "ip": "10.173.0.10",
        "session_ids": [123, 456],
        "links": [
          {
            "id": "direct/192.168.1.10:7733",
            "state": "up",
            "mode": "active_probe",
            "rtt_ms": 1.4,
            "loss_rate": 0.0,
            "jitter_ms": 0.2,
            "cost": 1.4,
            "relay": false,
            "tcp": false,
            "primary": true,
            "backup": false
          }
        ]
      }
    }
  }
  ```
- `GET /api/components` -> `200 OK`, `ComponentStatus[]` (unchanged shape from `engine.components()`).
- `GET /api/events?limit=50&peer=nas` -> `200 OK`, `RouterEvent[]`:
  - `limit`: optional `1..=500` (default `50`).
  - `peer`: optional exact peer name filter (applied before truncating to `limit`, or fetch up to 500 then filter by `peer` and take `limit`).
- `GET /api/config` -> `200 OK`, live reloaded `SettingsView` + runtime flags:
  ```json
  {
    "node": "laptop",
    "public_key": "ed25519:...",
    "direct_endpoints": ["192.168.1.20:7733"],
    "managed": false,
    "restart_required": false,
    "overlay": {
      "cidr": "10.173.0.0/16",
      "ip": "10.173.0.20",
      "mtu": 1200,
      "hosts_sync": true,
      "split_dns": false
    },
    "drivers": [
      {
        "driver": "direct",
        "enabled": true,
        "listen_port": null,
        "listen": "[::]:7733",
        "binary": "built in",
        "credentials": [],
        "options": {}
      },
      {
        "driver": "tailscale",
        "enabled": false,
        "listen_port": 7733,
        "listen": null,
        "binary": "/path/bin/braid-ts",
        "credentials": [
          { "name": "auth_key", "present": false, "source": "not configured" }
        ],
        "options": {}
      }
    ],
    "peers": [
      {
        "name": "nas",
        "ip": "10.173.0.10",
        "public_key": "ed25519:...",
        "static_direct": ["192.168.1.10:7733"],
        "underlay": [{ "driver": "tailscale", "addresses": ["100.64.0.10:7733"] }]
      }
    ],
    "routing": {
      "hysteresis": 0.15,
      "dup_small_bytes": 512,
      "dup_rate_limit_bytes_per_second": 131072,
      "dup_max_rtt_diff_ms": 150,
      "prefer": [{ "peer": "nas", "drivers": ["direct", "tailscale"] }]
    },
    "paths": {
      "config": "/path/braid.yaml",
      "identity": "/path/identity.key",
      "state": "/path/state",
      "socks": "/path/sock"
    }
  }
  ```
  *(Note: `public_key` comes from loading `Identity::load(config.private_key_path(&panel.base))` with graceful `None` fallback if missing; `direct_endpoints` comes from `ticket::local_direct_endpoints(...)`.)*
- `GET /api/invite` -> `200 OK`:
  ```json
  {
    "ticket": "braid1:...",
    "node": "laptop",
    "overlay_ip": "10.173.0.20",
    "public_key": "ed25519:...",
    "direct": ["192.168.1.20:7733"]
  }
  ```

#### New & Enhanced Action / Mutation Endpoints
- `POST /api/ping`
  - Body: `{ "peer": "nas", "count": 3 }` (`count` optional, default `3`, validated `1..=20`; returns `400` if invalid, `404` if peer unknown in running engine).
  - Runs `engine.ping(&peer)` for `count` rounds sequentially (matching `admin.rs`).
  - Response `200 OK`:
    ```json
    {
      "peer": "nas",
      "rounds": [
        { "links": { "direct/192.168.1.10:7733": 1.2 }, "fused_ms": 1.3 }
      ]
    }
    ```
- `POST /api/ticket/preview`
  - Body: `{ "ticket": "braid1:..." }`
  - Decodes ticket (`400` on malformed ticket), loads current `BraidConfig`, checks conflict & CIDR membership without writing to disk.
  - Response `200 OK`:
    ```json
    {
      "ticket": {
        "version": 1,
        "node": "nas",
        "overlay_ip": "10.173.0.10",
        "public_key": "ed25519:...",
        "direct": ["192.168.1.10:7733"]
      },
      "already_exists": false,
      "conflict": null
    }
    ```
    *(If ticket is self, outside CIDR, or key conflicts with existing peer, `conflict` contains the human-readable reason string while still returning `200 OK` so UI can render a clear inline warning.)*
- `POST /api/join`
  - Body: `{ "ticket": "braid1:..." }`
  - Returns `409 Conflict` if `check_conflict` fails, `400 Bad Request` on invalid ticket/CIDR/self-node.
  - Marks `dirty = true`, returns `200 OK`: `{ "ok": true, "restart_required": true, "peer": "<node>" }`.
- `DELETE /api/peers/{name}`
  - Removes peer `{name}` from `peers` mapping in `braid.yaml` (also removes any `routing.prefer.{name}` entry if present so config stays clean), validates with `BraidConfig::from_yaml`, writes with `0600`.
  - Returns `404 Not Found` if peer `{name}` does not exist in `braid.yaml`.
  - Marks `dirty = true`, returns `200 OK`: `{ "ok": true, "restart_required": true }`.
- `PUT /api/peers/{name}`
  - Body:
    ```json
    {
      "ip": "10.173.0.10",
      "static_direct": ["192.168.1.10:7733"],
      "underlay": [{ "driver": "tailscale", "addresses": ["100.64.0.10:7733"] }]
    }
    ```
    All fields optional (`Option<...>`). Updates existing peer in `braid.yaml`, validates with `BraidConfig::from_yaml` (rejects invalid SocketAddrs, out-of-CIDR IP, duplicate IP -> `400`), returns `404` if peer doesn't exist.
  - Marks `dirty = true`, returns `200 OK`: `{ "ok": true, "restart_required": true }`.
- `POST /api/overlay`
  - Body: `{ "node"?, "cidr"?, "ip"?, "mtu"?, "hosts_sync"?, "split_dns"? }`
  - Validates via `BraidConfig::apply_overlay_edit`, returns `400` on validation error.
  - Marks `dirty = true`, returns `200 OK`: `{ "ok": true, "restart_required": true }`.
- `POST /api/credential`
  - Body: `{ "driver": "tailscale" | "netbird" | "easytier" | "vnt", "value": "..." }`
  - Writes secret file (`0600`) AND ensures `braid.yaml` records the relative `*_file` key if not already configured (validated via `BraidConfig::from_yaml`).
  - Marks `dirty = true`, returns `200 OK`: `{ "ok": true, "restart_required": true }`.
- `POST /api/driver`
  - Body (`DriverEdit`, all optional except `driver`):
    ```json
    {
      "driver": "tailscale",
      "enabled": true,
      "listen": "[::]:7733",
      "listen_port": 7733,
      "network_id": "8056c2e21c000001",
      "network_name": "braid-et",
      "ip": "10.144.0.1",
      "peers": ["tcp://public.easytier.top:11010"]
    }
    ```
    - For `direct`: applies `enabled`, `listen`.
    - For sidecars: applies `enabled`, `listen_port`, and driver-specific fields (`zerotier.network_id`, `easytier.network_name`/`ip`/`peers`, `vnt.ip`).
    - Validates entire YAML with `BraidConfig::from_yaml` before writing (`0600`).
    - Marks `dirty = true`, returns `200 OK`: `{ "ok": true, "restart_required": true }`.
- `POST /api/routing`
  - Body (`RoutingEdit`, all fields optional):
    ```json
    {
      "hysteresis": 0.15,
      "dup_small_bytes": 512,
      "dup_rate_limit_bytes_per_second": 131072,
      "dup_max_rtt_diff_ms": 150,
      "prefer": [{ "peer": "nas", "drivers": ["direct", "tailscale"] }]
    }
    ```
    - Updates `routing` mapping in `braid.yaml`, validates with `BraidConfig::from_yaml` (`hysteresis` in `0.0..=1.0`, etc.), writes (`0600`).
    - Marks `dirty = true`, returns `200 OK`: `{ "ok": true, "restart_required": true }`.
- `POST /api/restart`
  - If `!panel.managed`, returns `409 Conflict` with `{ "error": "this node is not supervised; restart it yourself" }`.
  - If `panel.managed`, spawns delayed exit and returns `200 OK`: `{ "ok": true }`.

---

## 3. Frontend Architecture (`webui/` -> `crates/braid-core/src/webui_page.html`)

### 3.1 Tech Stack & Pinned Versions

- **Runtime**: React 19 (`react@^19.1.0`, `react-dom@^19.1.0`) + TypeScript 5.8+
- **UI SDK**: `@ui-sdk/react@0.1.0-beta.24` and `@ui-sdk/core@0.1.0-beta.24` (**exact pinned versions**; before writing components, read `webui/node_modules/@ui-sdk/react/docs/llms.txt` and `webui/node_modules/@ui-sdk/core/skills/ui-sdk/SKILL.md` to ensure 100% accurate component APIs & slot props!)
- **Build**: Vite 6 + `@vitejs/plugin-react` + `vite-plugin-singlefile` outputting directly to `../crates/braid-core/src/webui_page.html` (and keep `vite.config.ts` dev proxy forwarding `/api/*` to `http://127.0.0.1:7735` for convenient local dev).
- **Testing**: `vitest` + `@testing-library/react` + `jsdom` (unit & Agent Bridge / WebMCP tests).
- **Icons**: Lightweight inline SVG icons (or `lucide-react` tree-shaken) — NO external icon CDN.

### 3.2 Visual Design & Modern Web Standards

- **Aesthetic**: High-density, calm, precision network-operations console (inspired by Tailscale / Linear / Vercel technical instrumentation).
  - Clean neutral surfaces using CSS `light-dark()` + `@ui-sdk/core/web.css` imported first, overridden with Braid semantic tokens (`--braid-ok`, `--braid-warn`, `--braid-bad`, `--braid-accent`, tabular monospace metrics `font-variant-numeric: tabular-nums`).
  - **Color Scheme & FOUC Prevention** (Modern Web Guidance):
    - `<meta name="color-scheme" content="light dark">` in `index.html` followed immediately by a tiny synchronous inline `<script>` applying `localStorage.getItem("braid-color-scheme") ?? "light dark"`.
    - CSS `:root { color-scheme: light dark; }` with `&:has(> head > meta[name="color-scheme"][content="dark"])` and `light` overrides so `light-dark()` responds immediately without JS-only `.dark` hacks.
    - 3-state selector (`跟随系统` / `浅色` / `深色`) in Settings + quick toggle in Sidebar/Header, syncing `storage` events across tabs.
  - **Responsive Layout & Tables**:
    - Desktop: collapsible/fixed 232px sidebar + sticky header + fluid main canvas (max-width 1320px).
    - Narrow viewports (`< 860px`): horizontal scrollable top tabs + stacked cards; link tables wrapped in `tabindex="0" role="region"` with container queries (`@container`).
  - **Accessible Forms**:
    - Semantic `<form>`, `<Field>` + `<FieldLabel>` + `<FieldDescription>` + `<FieldError>`, blur-and-submit validation (clear error on input), `autocorrect="off" autocapitalize="none" spellcheck="false"` on technical fields (IP/CIDR/ticket/node name).
  - **Zero Full-DOM Wipe**:
    - 1.5s polling updates React state cleanly in-place without destroying form drafts, open modals/drawers, table selections, or scroll positions.
    - Keep up to 60 RTT samples per link in a rolling history store for smooth SVG sparklines (showing both primary RTT trend and mean reference line, with accurate color legend — fixing the old "紫色为主路" mismatch!).

### 3.3 Views & `@ui-sdk/react` Component Mapping

Use real `@ui-sdk/react/*` primitives throughout (so keyboard nav, ARIA, AND Agent Bridge all work natively):

1. **Global Shell**:
   - Navigation built with `@ui-sdk/react/tabs` (`value={activeView}`, synced with `location.hash`) so `Tabs` exposes `agent: { actions: ["setValue"], closed: true, reveals: true }` — letting AI agents discover and navigate across all 5 views (`概览`, `链路`, `组件`, `事件`, `设置`) seamlessly!
   - Top status summary chips (`对端`, `链路`, `主路`, `最佳 RTT`) + `⌘K` button triggering a **Command Palette** (`@ui-sdk/react/dialog` + `@ui-sdk/react/command`) to switch views, open any peer drawer, run Ping on any peer, open Join/Invite dialog, or toggle theme.
   - Persistent top banners (non-toast):
     - **Restart Required Banner** when `config.restart_required === true`: explains changes are written to `braid.yaml` and require restart; includes supervised **"立即重启"** button (triggers confirmation AlertDialog) or CLI restart hint when unmanaged.
     - **Credential Expiry Banners** (<= 21 days remaining or expired), dismissible per driver+expiry key.
   - Global **Toast Region** (`@ui-sdk/react/toast`) for async feedbacks (saved config, copied ticket, ping finished, error details).
2. **概览 (Overview)**:
   - Peer cards grid: status dot, node name, overlay IP, session IDs indicator, Best RTT / Loss / Up Channels stat tiles, SVG Sparkline (matching stroke color), top 6 active channels (showing driver label, remote address, relay/TCP badges with `@ui-sdk/react/tooltip`, RTT).
   - Card actions: **"测速 (Ping)"** (`@ui-sdk/react/button`, calls `POST /api/ping` with `count: 3`, shows inline fused RTT + per-link breakdown) and **"详情"** (opens **Peer Detail Drawer** via `@ui-sdk/react/drawer`).
   - Empty state with prominent **"添加节点"** button opening the Ticket Exchange Dialog.
3. **Peer Detail Drawer (`@ui-sdk/react/drawer`)**:
   - Inspect all links for the selected peer (including idle/down/handshaking), live interactive Ping tool (`count` selector + run button + per-round results table), configured `static_direct` & `underlay` addresses (with edit dialog via `PUT /api/peers/{name}`), and quick link to routing preference or remove peer.
4. **链路 (Links)**:
   - Filter bar: `@ui-sdk/react/input` (search address/peer/driver), `@ui-sdk/react/select` (filter by peer), `@ui-sdk/react/segmented-control` (filter by state: `全部` / `正常` / `异常`), plus sortable column headers (RTT, Loss, Jitter, Cost).
   - Responsive link matrix table showing peer, remote address, driver + Relay/TCP badges, state + probe mode (`主动探测` / `空闲探测`), RTT, Loss, Jitter, Cost, Role (`主路` / `备路`), and per-peer Ping action.
5. **组件 (Components)**:
   - All 6 drivers cards: live running status (merged from `/api/components` + `/api/config`), PID, underlay IP, restart count, restart backoff delay, binary path, SHA-256 checksum (truncated with copy/tooltip), credential expiry date, and `last_error` warning alert.
6. **事件 (Events)**:
   - Filter toolbar: Peer `@ui-sdk/react/select`, Limit `@ui-sdk/react/select` (`20` / `50` / `100` / `200`).
   - Event feed built with `@ui-sdk/react/timeline` showing timestamp, peer, `old_link → new_link` (with driver + address), reason tag (`链路可用` / `更优路径` / `探测超时` / `通道离线`), and `detection_ms`.
7. **设置 (Settings)** — Sub-tabs (`@ui-sdk/react/tabs`) to eliminate mega-page clutter:
   - **网段与节点**: `<Field>` + `<Input>` (`node`, `cidr`, `ip`), `<NumberInput>` (`mtu`, min 576, max 1500), `<Switch>` (`hosts_sync`, `split_dns`), submit via `POST /api/overlay`. Save button marked `data-agent-confirm="修改节点名或网段配置并写入 braid.yaml（重启后生效）"`.
   - **通道与凭据**: All 6 drivers cards with `<Switch>` (`enabled`), listen/port & driver-specific fields (`network_id`, `network_name`, `ip`, `peers`) saved via `POST /api/driver`, plus `<PasswordInput>` (`data-agent-secret`) for channel credentials saved via `POST /api/credential` (save button marked `data-agent-confirm`).
   - **对端与票据**: Peers table with:
     - **"交换票据 / 添加节点"** button opening `@ui-sdk/react/dialog`:
       - Tab/Step 1: 本机票据 (`GET /api/invite` -> displays `braid1:...`, copy button, and parsed local direct endpoints & public key).
       - Tab/Step 2: 粘贴对端票据 (`@ui-sdk/react/textarea`) -> **"预览票据"** (`POST /api/ticket/preview`, showing decoded node/IP/pubkey/endpoints & conflict banner) -> **"确认添加"** (`POST /api/join`, marked `data-agent-confirm`).
     - Per-peer **"编辑"** (`@ui-sdk/react/dialog`, `PUT /api/peers/{name}`) and **"移除"** (`@ui-sdk/react/alert-dialog`, `DELETE /api/peers/{name}`, marked `data-agent-confirm`).
   - **选路策略**: Editable form with `<NumberInput>` / `<Input>` for `hysteresis` (`0..1`, step `0.05`), `dup_small_bytes`, `dup_rate_limit_bytes_per_second`, `dup_max_rtt_diff_ms`, and per-peer driver preference editor (`prefer`), saved via `POST /api/routing` (marked `data-agent-confirm`).
   - **系统与 Agent**:
     - Paths (`config`, `identity`, `state`, `socks`) with copy buttons.
     - Appearance (`@ui-sdk/react/segmented-control`: `跟随系统` / `浅色` / `深色`).
     - Service status & **"重启节点"** button (when `managed === true`), protected by `@ui-sdk/react/alert-dialog` AND `data-agent-confirm="立即重启 Braid 节点进程，隧道连接将短暂中断"`.
     - **Agent Bridge & WebMCP 诊断卡片**: displays Bridge readiness, WebMCP (`document.modelContext`) status (`已注册` / `当前浏览器不支持 WebMCP`), live component count from `agent.snapshot()`, button to inspect current JSON snapshot in a `@ui-sdk/react/dialog`, and live Agent Action Audit Log from `agent.subscribe()`.

---

## 4. Agent Bridge & WebMCP Specification (`webui/src/agent.ts`)

1. **Single Bridge Instance**:
   - Call `createAgent({ allow })` from `@ui-sdk/react/agent` once at startup (before rendering `<App />`, or in module top-level before `createRoot().render()`).
   - Call `registerTools(agent, { allow })` from `@ui-sdk/react/agent` to register `snapshot`, `act`, and `query` onto `document.modelContext` when supported by the browser (and handle cleanup cleanly on HMR/unmount).
   - Expose read/debug handle on `window.__braidAgent`:
     ```ts
     window.__braidAgent = {
       agent,
       tools: agent.tools,
       webmcpSupported: typeof document !== "undefined" && Boolean((document as any).modelContext?.registerTool),
       webmcpRegistered: boolean,
       getAuditLog: () => AgentAuditEntry[],
     }
     ```
2. **Permission & Confirmation Gate (`allow`)**:
   - Both `createAgent({ allow })` and `registerTools(agent, { allow })` MUST inspect `step.confirm`.
   - When `step.confirm` is truthy (any element marked `data-agent-confirm`):
     - Do **NOT** blindly return `true` and do **NOT** rely solely on blocking `window.confirm` if an in-app async confirmation dialog can be shown cleanly!
     - Implement an in-app **Agent Confirmation AlertDialog** driven by a Promise queue (`requestAgentApproval(step, signal): Promise<boolean>`): displays the action label, target ref, arguments summary (redacting any secret values), and `step.confirm` warning text, with **"拒绝"** (`false`) and **"允许执行"** (`true`). Respects `signal.addEventListener("abort", ...)` to close cleanly on timeout/cancel.
   - When `step.confirm` is empty (safe navigation, filtering, reading, opening peer drawer, running Ping, previewing ticket, toggling theme): allow automatically (`true`) and record to audit log.
3. **Secret Hygiene**:
   - All credential inputs use `@ui-sdk/react/password-input` AND sit inside `data-agent-secret` wrappers, guaranteeing `snapshot()`, `act()` results, and `subscribe()` emit `"[redacted]"` once filled and never leak keys.
4. **Action Audit Stream**:
   - Subscribe via `agent.subscribe((change) => ...)` and capture entries (`timestamp`, `source`, `component`, `label`, `key`, `value`, `reason`) in a ring buffer (latest 50 entries) visible under `设置 -> 系统与 Agent`.
5. **Accessible Naming Discipline**:
   - Every `@ui-sdk/react` interactive component MUST have a clear, unique, human-readable label (`aria-label` or `<FieldLabel>`) so `agent.snapshot()` produces unambiguous refs and labels (e.g., `"节点名"`, `"网段 CIDR"`, `"本机 IP"`, `"MTU"`, `"托管 /etc/hosts"`, `"Split DNS"`, `"保存网段"`, `"搜索链路"`, `"筛选对端"`, `"测速 nas"`, `"重启节点"`).

---

## 5. Acceptance & Verification Plan

The refactor is accepted ONLY when ALL of the following pass:

### A. Backend Rust Verification
1. `cargo test -p braid-core --lib` — all existing + new `config`/`ticket` unit tests pass.
2. `cargo test -p braid-core --test webui_api` — integration tests against a real `BraidEngine` + `WebUi` verify:
   - `GET /` serves HTML (`200 OK`, `text/html`).
   - `GET /nonexistent` returns `404 Not Found` (not `200`).
   - `GET /api/config` returns all 6 drivers (including disabled sidecars), `public_key`, `direct_endpoints`, `restart_required: false`.
   - `POST /api/overlay` updates YAML including `split_dns`, rejects out-of-CIDR IP with `400`, flips `GET /api/config` to return fresh values + `restart_required: true`.
   - `POST /api/driver` toggles a sidecar (`tailscale` enabled=true, custom `listen_port`) and configures `zerotier.network_id`, persisted & validated.
   - `POST /api/credential` writes `0600` secret file AND writes `auth_key_file` into `braid.yaml` so `BraidConfig::load` & `driver_options` actually read the written key!
   - `POST /api/routing` updates `hysteresis`, `dup_*`, `prefer`, rejects invalid `hysteresis: 2.0` with `400`.
   - `GET /api/invite` -> `POST /api/ticket/preview` (clean preview + conflict preview) -> `POST /api/join` (adds peer; conflicting key returns `409`) -> `PUT /api/peers/{name}` (updates endpoints) -> `DELETE /api/peers/{name}` (removes peer; missing peer returns `404`).
   - `POST /api/ping` returns `{ peer, rounds }` for a configured peer and `404` for an unknown peer.
   - `GET /api/events?peer=nas&limit=10` filters cleanly.
   - `POST /api/restart` returns `409` when unmanaged.
3. `cargo test -p braid-core --test failover` and `cargo build -p braid-cli` succeed cleanly with zero warnings introduced.

### B. Frontend Build & Automated Test Verification
1. `pnpm --dir webui typecheck` (`tsc --noEmit`) passes with 0 errors.
2. `pnpm --dir webui test` (`vitest run`) passes:
   - Core views render correctly with mocked API responses (Overview, Links filtering, Components, Events timeline, Settings forms, Peer Drawer, Ticket Dialog).
   - 1.5s polling does NOT clobber user input in active forms or close open dialogs/drawers.
   - **Agent Bridge tests**: `agent.snapshot()` returns labelled components; `agent.query({ closed: true })` discovers components across tabs; `agent.act()` navigates tabs / filters links; secret password inputs report `"[redacted]"`; `data-agent-confirm` controls trigger `allow(step)` with `step.confirm` and fail cleanly when refused!
   - **WebMCP test**: with a mocked `document.modelContext.registerTool`, `registerTools` registers `snapshot`, `act`, and `query` with expected annotations and enforces `allow`.
3. `pnpm --dir webui build` generates `crates/braid-core/src/webui_page.html`:
   - Contains **ZERO** external `http://` or `https://` `<script src>` / `<link href>` / `@import` URLs (100% offline verified).
   - Re-compiling `cargo build -p braid-cli` embeds the new HTML cleanly.

### C. Live End-to-End Browser Verification
1. Boot a real local `braid up --no-tun --no-open --config <temp-config>` (or 2-node local direct link fixture) serving the compiled WebUI on `127.0.0.1:<port>`.
2. Open in real browser / Playwright / Chrome DevTools:
   - Zero console errors, zero failed network requests, zero external requests.
   - Exercise all 5 tabs, theme switch (Light/Dark/System), Peer Drawer + live Ping, Ticket Invite/Preview/Join, Overlay/Driver/Routing save, Restart Required banner, and Credential Password show/hide.
   - Run live `window.__braidAgent.agent.snapshot()`, `agent.query()`, and `agent.act()` in the real page context, confirming safe actions execute and `data-agent-confirm` actions pop the in-app confirmation modal.
   - Test with a mock `document.modelContext` injected before load to confirm WebMCP tool registration reports `已注册` and invokes cleanly.
