# Braid Decentralized Signed Component Updates & Rank System Spec (Plan A)

## 1. Goals

1. **Component-Level Versioning & Rank (`semver` + `rank` + `proto_abi`)**:
   - Split Braid into 6 independently versioned & upgradeable components:
     - `core` (`braid` — engine, CLI, and embedded offline WebUI `webui_page.html`)
     - `tailscale` (`braid-ts`)
     - `netbird` (`braid-nb`)
     - `easytier` (`braid-et`)
     - `zerotier` (`braid-zt`)
     - `vnt` (`braid-vnt`)
   - Every component carries a normalized `target` (`linux-x86_64`, `linux-aarch64`, `darwin-arm64`, `darwin-x86_64`, `windows-x86_64`), semantic version `semver`, monotonic build rank `rank: u64`, compatibility gate `proto_abi: u16`, and binary `sha256`.
   - Deterministic upgrade comparison: `(parsed_semver, rank)` lexicographic ordering (`0.1.0 rank 2 > 0.1.0 rank 1`, `0.2.0 rank 1 > 0.1.0 rank 999`).
   - Updating a single channel sidecar only increments that channel's rank and hot-replaces ONLY that sidecar with zero downtime to `core` or other channels. Updating `core` automatically brings the updated embedded WebUI along with it.

2. **Plan A Cryptographic Trust (Dedicated Ed25519 Release Signing Key)**:
   - Releases are signed with a dedicated Ed25519 **Release Signing Key** (`braid release keygen`), separate from node transport identities (`identity.key`).
   - Nodes configure trusted release public keys in `update.trusted_signers` (`ed25519:<base64>`).
   - Compromise of an individual edge node cannot forge a higher-rank binary for the rest of the mesh.
   - Updates are **never applied silently**: nodes discover, verify, and display available signed upgrades; applying requires explicit user action (WebUI click with Agent Bridge `data-agent-confirm` approval gate, or explicit CLI command).

3. **Zero-Server Encrypted Mesh Distribution (Including Cross-Platform Staging)**:
   - Signed manifests are broadcast via existing encrypted `FrameType::Control` gossip (`ControlMessage::ReleaseAnnounce(SignedReleaseManifest)`).
   - Binary artifacts are served over an overlay-only TCP HTTP/1.1 endpoint (`<overlay_ip>:<update.serve_port>`, default `7737`), traveling over Braid's 5-channel encrypted mesh (never exposed on public interfaces; rejects peers outside `overlay.cidr`).
   - Nodes advertise both their own platform's artifacts AND any cross-platform signed releases staged in `<base>/releases/` (e.g., `dell` `linux-x86_64` can stage & serve a `darwin-arm64` build for `mac`!).
   - Once a node downloads and verifies an artifact, it caches it in `<base>/releases/` and automatically seeds it to other peers.

4. **Safe Atomic Apply + Automatic Rollback**:
   - **Sidecars**: write `.new` (`0o755`) -> pre-flight `--self-test` (5s timeout) -> backup `.prev` -> atomic `rename` -> live `SidecarSupervisor::reload_binary(...)` -> verify startup health within 15s -> automatic rollback to `.prev` if startup fails!
   - **Core (`braid`)**: write `.new` (`0o755`) -> pre-flight `--version` (5s timeout) -> backup `.prev` -> atomic `rename` -> write `<base>/state/pending_core_upgrade.json` -> supervised restart (when `managed == true`) -> startup watchdog rolls back to `.prev` if the new binary fails to stabilize after 2 failed boot attempts!

---

## 2. Exact Configuration Schema (`crates/braid-core/src/config.rs`)

Add optional `update: UpdateConfig` to `BraidConfig` (`#[serde(default)]`, 100% backward compatible):

```rust
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct UpdateConfig {
    /// Enable encrypted release manifest gossip and mesh artifact serving/fetching.
    pub enabled: bool,
    /// Ed25519 public keys ("ed25519:...") trusted to sign component releases.
    #[serde(default)]
    pub trusted_signers: Vec<String>,
    /// Overlay TCP port for serving verified release binaries over the encrypted mesh (default 7737).
    pub serve_port: u16,
    /// Optional directory storing signed manifests and binaries (default "<base>/releases").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_dir: Option<PathBuf>,
}
```

Defaults:
- `enabled: true`
- `trusted_signers: Vec::new()`
- `serve_port: 7737`
- `store_dir: None` (resolves via `config.update_store_dir(base)` -> `base.join("releases")`)

Validation in `BraidConfig::validate()`:
- `serve_port != 0`
- Every entry in `trusted_signers` must parse cleanly with `parse_public_key` (reject weak/malformed/duplicate keys).
- Add `UpdateConfigEdit` and `BraidConfig::apply_update_config_edit(path, &UpdateConfigEdit)` for atomic YAML persistence.
- Strip `update.trusted_signers` and `update.enabled` from `restart_fingerprint` when live-updated (or keep `serve_port`/`store_dir` restart-sensitive only if changed; better yet, live-rebind `serve_port` too so `POST /api/updates/config` NEVER requires a daemon restart!).

---

## 3. Component Versioning, Signed Manifests & Gossip (`crates/braid-core/src/update.rs`, `sync.rs`)

### 3.1 Component & Target Types (`update.rs`)
```rust
pub const CORE_PROTO_ABI: u16 = 1;
pub const SIDECAR_PROTO_ABI: u16 = 1;
pub const MAX_RELEASE_BYTES: u64 = 256 * 1024 * 1024; // 256 MiB
pub const MAX_RELEASE_NOTES_CHARS: usize = 120;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ComponentKind {
    Core,
    Tailscale,
    Netbird,
    Easytier,
    Zerotier,
    Vnt,
}
```
- `ComponentKind::all() -> [ComponentKind; 6]`
- `ComponentKind::binary_name(self) -> &'static str` (`"braid"`, `"braid-ts"`, `"braid-nb"`, `"braid-et"`, `"braid-zt"`, `"braid-vnt"`).
- `ComponentKind::driver(self) -> Option<DriverKind>` (`None` for `Core`, `Some(DriverKind::...)` for sidecars).
- `ComponentKind::supported_proto_abi(self) -> u16` (`CORE_PROTO_ABI` for `Core`, `SIDECAR_PROTO_ABI` for sidecars).
- `current_target() -> &'static str`:
  - `linux` + `x86_64` -> `"linux-x86_64"`
  - `linux` + `aarch64` -> `"linux-aarch64"`
  - `macos` + `aarch64` -> `"darwin-arm64"`
  - `macos` + `x86_64` -> `"darwin-x86_64"`
  - `windows` + `x86_64` -> `"windows-x86_64"`
  - fallback `concat!(...)` / runtime format.
- `core_build_version() -> (String, u64, u16)`:
  - `semver`: `env!("CARGO_PKG_VERSION")`
  - `rank`: `option_env!("BRAID_BUILD_RANK").and_then(|s| s.parse().ok()).unwrap_or(1)`
  - `proto_abi`: `CORE_PROTO_ABI`
- Semver parsing & rank ordering:
  - `parse_semver(s: &str) -> Result<(u64, u64, u64)>` (strict `MAJOR.MINOR.PATCH`, numeric components, no whitespace).
  - `is_higher_version(candidate_semver, candidate_rank, current_semver, current_rank) -> Result<bool>`: compares `(parse_semver(candidate), candidate_rank) > (parse_semver(current), current_rank)`.

### 3.2 `SignedReleaseManifest` & `ControlMessage::ReleaseAnnounce`
```rust
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignedReleaseManifest {
    pub component: ComponentKind,
    pub target: String,
    pub semver: String,
    pub rank: u64,
    pub proto_abi: u16,
    pub sha256: String,
    pub size: u64,
    pub signer_pubkey: String,
    pub created_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    pub signature: String,
}
```
- Domain-separated canonical transcript `b"braid-release-v1\0"` hashing/encoding every field unambiguously (length-prefixed strings + big-endian ints).
- `SignedReleaseManifest::sign(&Identity, ...)` and `SignedReleaseManifest::verify(&self, trusted_signers: &[VerifyingKey]) -> Result<()>`:
  - Validates `target`, `parse_semver`, `proto_abi >= 1`, `sha256` (64 lowercase hex), `1 <= size <= MAX_RELEASE_BYTES`, `notes` length <= 120 chars.
  - Verifies `signer_pubkey` parses and IS PRESENT in `trusted_signers`.
  - Verifies Ed25519 signature over canonical transcript.
  - Also provide `verify_signature_only(&self) -> Result<VerifyingKey>` for CLI inspection (`braid release verify`), while mesh gossip/apply ALWAYS requires membership in `trusted_signers`!
- Extend `ControlMessage` in `crates/braid-core/src/sync.rs`:
  ```rust
  pub enum ControlMessage {
      MetaUpdate(SignedMeta),
      PeerAnnounce(SignedPeer),
      ExitCap(SignedExitCap),
      ReleaseAnnounce(ReleaseOffer),
      SyncReq,
  }

  #[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
  pub struct ReleaseOffer {
      pub manifest: SignedReleaseManifest,
      pub serve_port: u16,
  }
  ```
  - Check serialized JSON size of `ReleaseAnnounce` stays strictly `<= MAX_CONTROL_PAYLOAD_LEN` (1024 bytes — typically ~420 bytes!).
  - When a peer receives `ControlMessage::ReleaseAnnounce(offer)`:
    1. Verify `offer.manifest.verify(&trusted_signers)` (silently ignore/drop if signer is not in `trusted_signers` or invalid!).
    2. Record that peer `peer_name` (with `peer.ip` and `offer.serve_port`) holds `offer.manifest` (`sha256`).
    3. If this manifest is newer than what we've already seen for `(component, target, sha256)`, re-gossip to other peers? Wait: ONLY re-gossip `ReleaseOffer` with OUR `serve_port` if WE actually have the binary cached locally! For remote peers' offers, record `(peer_name, peer.ip, offer.serve_port)` as a seed source so clients fetch directly from peers that actually hold the binary (and once a peer downloads & caches it in `<base>/releases/`, it immediately announces itself as a new seed!).
    - That avoids false seed claims AND naturally cascades across multi-hop meshes as nodes download or stage packages!

### 3.3 Local Release Store & Installed Component Ledger (`<base>/releases/` & `<base>/state/components.json`)
- **Release Store (`<base>/releases/`)**:
  - Layout per artifact:
    - `<component>-<target>-<sha256[..12]>.json` -> `SignedReleaseManifest` JSON
    - `<sha256>.bin` -> exact raw executable binary
  - `ReleaseStore::scan(trusted_signers: &[VerifyingKey])`:
    - Reads all `*.json` manifests in `store_dir`.
    - For each valid manifest: checks `<sha256>.bin` exists, its file size == `manifest.size`, and its cached/computed SHA-256 == `manifest.sha256` (cache `(path, mtime, size) -> sha256` in memory so periodic 5s rescans don't re-hash 15MB binaries every 5 seconds!).
    - Returns all locally available signed releases (both trusted and untrusted flag, though only **trusted** manifests are gossiped to peers or eligible for apply!).
  - `ReleaseStore::pack(...)` (used by `braid release pack`):
    - Streams binary, computes `sha256` & `size`, signs `SignedReleaseManifest`, atomically writes `<sha256>.bin` and `<component>-<target>-<sha256[..12]>.json`.
- **Installed Component Ledger (`<base>/state/components.json`)**:
  - Stores `{ components: BTreeMap<ComponentKind, InstalledRecord> }` where `InstalledRecord = { target, semver, rank, proto_abi, sha256, updated_ms }`.
  - On startup & on `GET /api/updates`:
    - Reconciles each component's actual binary path on disk (`current_exe()` for `Core`, resolved sidecar binary path for sidecars):
      - Computes file SHA-256 (cached by `(path, mtime, size)`).
      - If ledger's `sha256` matches disk `sha256` -> uses ledger's `(semver, rank, proto_abi)`.
      - Else if any trusted manifest in `ReleaseStore` matches `(component, current_target, sha256)` -> adopts its `(semver, rank, proto_abi)`!
      - Else for `Core` -> uses `core_build_version()` (`(CARGO_PKG_VERSION, CORE_RANK, CORE_PROTO_ABI)`).
      - Else for sidecars -> uses live `SidecarSnapshot.start.version` (or `"0.1.0"`) with `rank: 0, proto_abi: SIDECAR_PROTO_ABI` (if binary exists on disk) or `installed: null` (if binary file does not exist).

---

## 4. Encrypted Overlay Artifact Server & Fetcher (`crates/braid-core/src/update_server.rs`)

- Pure Tokio async HTTP/1.1 server (zero new crate dependencies!):
  - Binds `<overlay_ip>:<update.serve_port>` (or injectable bind address for tests, e.g. `127.0.0.1:0`!).
  - **Source IP Guard**: Rejects any connection whose peer IP is not inside `overlay.cidr` (unless `allow_loopback_peers: true` in tests).
  - Routes:
    - `GET /v1/manifests` -> returns JSON array of locally staged trusted `SignedReleaseManifest`s.
    - `GET /v1/artifacts/<sha256>` -> validates `<sha256>` is strictly 64 lowercase hex chars (no `/`, no `..`), verifies it matches a locally staged trusted manifest, streams `<store_dir>/<sha256>.bin` with `Content-Length` & `application/octet-stream`!
  - **Client Fetch (`fetch_artifact`)**:
    - Given a `SignedReleaseManifest` and candidate seed `SocketAddr`s (ordered by lowest peer RTT):
    - Connects over TCP to `<seed_overlay_ip>:<seed_serve_port>` (which transparently traverses Braid's encrypted 5-channel TUN!).
    - Sends `GET /v1/artifacts/<sha256> HTTP/1.1`, parses status `200 OK` and `Content-Length`, streams body into a temp file in `store_dir`, enforcing `<= manifest.size` and exact `size` + `sha256` match!
    - Atomically persists `<sha256>.bin` and `<component>-<target>-<sha256[..12]>.json` into local `ReleaseStore` so this node immediately becomes a seed for other peers too!
    - Tries next seed peer automatically if the first seed fails or disconnects.

---

## 5. Atomic Apply, Sidecar Hot-Reload & Core Watchdog Rollback (`update.rs`, `transport.rs`, `engine.rs`, `main.rs`)

### 5.1 Sidecar Hot-Reload (`crates/braid-core/src/transport.rs`)
- Add `SidecarSupervisor::reload(&self, new_sha256: Option<String>) -> Result<()>` (or watch/command channel to `SupervisorTask`):
  - Updates `options.sha256` if `new_sha256` is supplied.
  - Terminates the running child cleanly (reusing existing `stop_child`), resets backoff delay to 0, and immediately launches the updated binary on disk!
  - Wait up to 15s (configurable in tests) for a fresh `StartResult` (or failure/exit) and return `Ok(SidecarSnapshot)` or `Err(...)`.
- Sidecar Apply Flow (`apply_sidecar_update`):
  1. Verify `manifest.component != ComponentKind::Core`, `manifest.target == current_target()`, `manifest.proto_abi <= SIDECAR_PROTO_ABI`, signature trusted, binary cached & `sha256` verified.
  2. Resolve target binary path on disk (`<base>/bin/<binary_name>` or configured `binary`). Create parent dirs if missing.
  3. Copy cached `<sha256>.bin` to `<target>.new` and set executable permissions (`0o755` on Unix).
  4. **Pre-flight self-test**: Run `<target>.new --self-test` with 5s timeout (verify exit status 0). If it fails, delete `<target>.new` and abort before touching the live binary!
  5. **Backup & atomic swap**: If `<target>` exists, copy it atomically to `<target>.prev` (`0o755`). Rename `<target>.new` -> `<target>`.
  6. Update `braid.yaml` `drivers.<kind>.sha256` ONLY if `braid.yaml` already pinned a `sha256` for that driver (so existing pinning doesn't reject the newly updated binary!).
  7. If the sidecar is currently running in `BraidEngine`, call `supervisor.reload(...)` and verify healthy startup:
     - If reload fails -> restore `<target>.prev` -> `<target>` (and revert pinned `sha256` if updated), reload previous binary, and return an error explaining automatic rollback succeeded!
  8. Record new `InstalledRecord` in `<base>/state/components.json` and return `{ ok: true, hot_reloaded: true, restart_triggered: false, restart_required: false }`.

### 5.2 Core Update & Startup Watchdog (`crates/braid-core/src/update.rs`, `crates/braid-cli/src/main.rs`)
- Core Apply Flow (`apply_core_update`):
  1. Verify `manifest.component == ComponentKind::Core`, `manifest.target == current_target()`, signature trusted, binary cached & `sha256` verified.
  2. Resolve current executable path (`std::env::current_exe()` canonicalized, or overridden path in tests).
  3. Copy cached `<sha256>.bin` to `<exe>.new` (`0o755`).
  4. **Pre-flight check**: Run `<exe>.new --version` with 5s timeout (verify exit status 0). If it fails, remove `<exe>.new` and abort cleanly!
  5. **Backup & atomic swap**: Copy current `<exe>` to `<exe>.prev` (`0o755`), then atomically `fs::rename(<exe>.new, <exe>)` (on Unix this replaces the directory entry cleanly while the current process keeps running!).
  6. Write `<base>/state/pending_core_upgrade.json`:
     `{ from_sha256, to_sha256, to_semver, to_rank, backup_path, target_path, attempts: 0, created_ms }`.
  7. Update `<base>/state/components.json` with the new `Core` record.
  8. In `webui.rs`: if `panel.managed` (`INVOCATION_ID` or `XPC_SERVICE_NAME`), schedule graceful shutdown & exit (`restart_triggered: true`, `restart_required: false`) so systemd/launchd immediately boots the new `braid` binary (with updated WebUI!). Otherwise return `restart_triggered: false, restart_required: true`.
- **Startup Watchdog (`crates/braid-cli/src/main.rs`)**:
  - Right at the start of `braid up`: call `update::check_pending_core_upgrade(&state_dir)`:
    - If `pending_core_upgrade.json` exists:
      - Increment `attempts` and write back.
      - If `attempts > 2`: copy/rename `backup_path` back to `target_path`, remove `pending_core_upgrade.json`, log error `"core upgrade failed stability check; rolled back to previous binary"`, and exit with code 1 so systemd/launchd boots the restored previous binary!
  - After `BraidEngine::start` & `WebUi::start` succeed: spawn a small watchdog task that waits 10s (or immediately confirms in `--no-tun`), verifies the engine is still responsive (`engine.status().await.is_ok()`), and deletes `pending_core_upgrade.json` (`"core upgrade confirmed"`).

---

## 6. CLI & WebUI HTTP API Contract

### 6.1 CLI Subcommands (`crates/braid-cli/src/main.rs`)
Add `braid release <subcommand>`:
- `braid release keygen --out <path>` -> generates Ed25519 release signing key (`0o600`), prints `ed25519:<base64>` public key.
- `braid release pack --key <path> --component <core|tailscale|netbird|easytier|zerotier|vnt> --binary <path> [--target <triple>] [--semver <x.y.z>] [--rank <u64>] [--proto-abi <u16>] [--notes <text>] [--store <dir>] [--config <braid.yaml>]` -> signs and writes binary + manifest JSON into the store directory (defaults: `--target` = current host target, `--semver` = workspace version, `--rank` = current Unix timestamp secs, `--proto-abi` = component default, `--store` = config's `update_store_dir` if `--config` given else `./releases`).
- `braid release list [--config <braid.yaml>] [--store <dir>]` -> lists local signed releases & installed component ranks (formatted cleanly for humans, plus `--json`).

### 6.2 WebUI HTTP API (`crates/braid-core/src/webui.rs`)
1. **`GET /api/updates`**:
   - Returns:
     ```json
     {
       "enabled": true,
       "target": "linux-x86_64",
       "serve_port": 7737,
       "store_dir": "/path/to/releases",
       "trusted_signers": ["ed25519:..."],
       "managed": true,
       "pending_core_upgrade": false,
       "serve_active": true,
       "serve_error": null,
       "components": [
         {
           "component": "core",
           "binary": "/path/to/braid",
           "installed": { "semver": "0.1.0", "rank": 1, "proto_abi": 1, "sha256": "..." },
           "available": {
             "semver": "0.1.0",
             "rank": 1765400000,
             "proto_abi": 1,
             "sha256": "...",
             "size": 14820112,
             "signer_pubkey": "ed25519:...",
             "created_ms": 1765400000000,
             "notes": "修复 macOS 出口节点路由",
             "sources": ["dell", "ubuntu"],
             "local_cached": false,
             "compatible": true,
             "incompatible_reason": null,
             "is_upgrade": true
           }
         }
       ],
       "staged_releases": [
         {
           "component": "core",
           "target": "darwin-arm64",
           "semver": "0.1.0",
           "rank": 1765400000,
           "proto_abi": 1,
           "sha256": "...",
           "size": 13500000,
           "signer_pubkey": "ed25519:...",
           "created_ms": 1765400000000,
           "notes": "...",
           "sources": ["dell"],
           "local_cached": true
         }
       ]
     }
     ```
2. **`POST /api/updates/config`**:
   - Body (`UpdateConfigEdit`, all optional): `{ "enabled"?: bool, "trusted_signers"?: string[], "serve_port"?: u16 }`
   - Persists to `braid.yaml` + updates running engine live (re-scans store & re-gossips immediately if `trusted_signers` changed!).
   - Returns `{ "ok": true, "restart_required": false, "updates": <UpdatesStatus> }`.
3. **`POST /api/updates/scan`**:
   - Immediately rescans local `store_dir` and gossips trusted manifests across the mesh.
   - Returns `{ "ok": true, "updates": <UpdatesStatus> }`.
4. **`POST /api/updates/apply`**:
   - Body: `{ "component": "core" | "tailscale" | ..., "sha256"?: "<64-hex>" }`
   - Downloads over encrypted mesh if not cached locally, verifies release key signature & SHA-256 & compatibility, applies atomically with self-test & rollback guard.
   - Returns `{ "ok": true, "component": "...", "semver": "...", "rank": 1765400000, "hot_reloaded": true, "restart_triggered": false, "restart_required": false }`.
5. Also expose `update: UpdateConfig` in `GET /api/config` (excluded from `restart_fingerprint` since live-applied!).

---

## 7. Frontend Requirements (`webui/src/`)

Keep the exact **V2 Dark Matte Instrument × V3 Warm Stone Paper Instrument** aesthetic, zero forbidden words (`对端`, `融合`, `主动探测`, `空闲探测`, `票据`, `覆盖网络`, `托管`, `选路`), 100% offline single-file HTML, and full Agent Bridge + WebMCP compatibility!

1. **Zero-Clutter Update Indicator**:
   - Poll `GET /api/updates` alongside status/config (gracefully optional if talking to an older daemon without `/api/updates`).
   - When `upgradeCount > 0`, show a subtle compact badge on the top `设置` tab (e.g. small amber/accent dot or count pill) — zero banners when everything is up to date!
2. **Settings -> `组件更新` Tab (`webui/src/Settings.tsx`, `webui/src/UpdatePanel.tsx`)**:
   - Add **`组件更新`** tab in Settings sidebar (`本机网络` | `通道` | `节点管理` | `路由` | `组件更新` | `系统与 Agent`).
   - **Section 1: 本机组件与加密更新** (header shows platform `linux-x86_64` / `darwin-arm64`, mesh transfer port `7737`, and `扫描本地缓存` button):
     - Crisp instrument list/table of all 6 components (`核心程序 · 含 Web 界面` / `Tailscale` / `NetBird` / `EasyTier` / `ZeroTier` / `VNT`):
       - Current installed badge: `v0.1.0 · 等级 1` (or `未安装` when sidecar binary absent).
       - Mesh highest verified version: if `available && available.is_upgrade`, highlight `v0.1.0 · 等级 N`, source nodes (`来自 dell, ubuntu`), size (`14.1 MB`), release notes, and 1-click **`加密更新`** button (with `data-agent-confirm`, explaining `core` restarts with updated WebUI / sidecar hot-reloads without dropping other channels!).
       - If `!available.compatible`, show inline warning (`available.incompatible_reason`) and disable the button.
       - If already latest, show crisp muted `已是最新`.
   - **Section 2: 受信任发布公钥（方案 A）**:
     - List of `trusted_signers` (`ed25519:...` with monospace truncation + copy + remove button with `data-agent-confirm`).
     - Inline input + **`添加公钥`** button (`POST /api/updates/config`, live effect without restart).
     - Compact 2-line CLI hint block (`braid release keygen` / `braid release pack`) so the operator remembers the exact publish command!
   - **Section 3: 网内分发缓存（跨平台）** (shown when `staged_releases.length > 0`):
     - Compact list of all signed manifests cached across the mesh (including other platforms like `darwin-arm64` staged on `dell` for `mac`!), showing `component`, `target`, `vX.Y.Z · 等级 N`, size, and seed nodes.
3. **WebMCP**:
   - Keep `braid_status` and optionally register `braid_updates` (read-only status of component ranks & available signed upgrades).

---

## 8. Verification Criteria

1. **Rust (`cargo test -p braid-core --lib --test webui_api --test mesh_sync --test failover --test exit_node --test component_update && cargo clippy -p braid-core -p braid-cli --all-targets -- -D warnings`)**:
   - `SignedReleaseManifest` sign/verify, tampered binary/notes rejection, untrusted signer rejection, semver+rank ordering tests.
   - 2-node encrypted mesh gossip + overlay HTTP artifact download + cache seeding test (`dell` packs a signed release -> `ubuntu` discovers via encrypted `ReleaseAnnounce` -> downloads & verifies over HTTP -> caches locally).
   - Sidecar atomic swap + `--self-test` verification + failure rollback to `.prev` test (using a tiny executable shell/script binary fixture!).
   - Core upgrade atomic swap + `pending_core_upgrade.json` 2-attempt watchdog rollback test!
   - `GET /api/updates`, `POST /api/updates/config`, `POST /api/updates/scan`, `POST /api/updates/apply` WebUI API tests + CLI `braid release keygen` / `pack` / `list` test.
   - Apple Silicon macOS target Clippy (`aarch64-apple-darwin` if installed) + Linux Clippy both 0 warnings.
2. **Frontend (`pnpm --dir webui typecheck && pnpm --dir webui test && pnpm --dir webui build`)**:
   - New Vitest tests covering `组件更新` panel rendering, upgrade badge count, adding/removing trusted signer public key, triggering `POST /api/updates/apply` with Agent Bridge approval gate, incompatible ABI guard, and cross-platform staged releases list.
   - Zero forbidden words, `impeccable detect` returns `[]`, offline HTML has 0 external URLs.
3. **Release Build & Live Playwright Visual Inspection**:
   - `cargo build --release -p braid-cli` succeeds cleanly.
   - Playwright audit across Dark Matte, Warm Stone Light, and Mobile `390×844` verifying the `组件更新` panel, upgrade badge, staged cross-platform releases, zero errors, zero overlaps, zero horizontal overflow.
