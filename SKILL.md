---
name: braid
description: >-
  Install, configure, pair, verify, and diagnose Braid (single-process multi-path
  overlay network) on Linux, macOS, Windows, or Android. Covers release download
  with SHA-256 verification, source fallback, service setup, device pairing, and
  live log/runtime inspection.
---

# Braid — AI Agent Setup & Diagnostics Guide

Use this guide when a user asks you to install, configure, upgrade, pair, or troubleshoot **Braid** on this machine.

- **Repository**: `https://github.com/dengjzy/braid`
- **Releases**: `https://github.com/dengjzy/braid/releases`
- **Docs**: `https://github.com/dengjzy/braid/tree/main/docs`

---

## Hard Safety Rules (Always Follow)

1. **Ask before elevating privileges or modifying host networking**: Creating a system TUN device, installing a systemd/launchd service, or modifying OS routes/firewall requires administrator privileges. Ask the user before running `sudo` or elevated commands.
2. **Never overwrite or copy device identity**: Every machine must keep its own `identity.key` and `braid.yaml`. Never copy keys or configs from another device, and never overwrite existing `identity.key` or `braid.yaml` without explicit confirmation.
3. **Human approves pairing**: When pairing two devices, let the user visually compare the 6-digit confirmation code and approve the request.
4. **Never leak secrets**: Never print or upload `identity.key`, `private_key`, invite codes/tickets (`braid1:`..`braid5:`), or provider credentials (`auth_key`, `setup_key`, `token`, `secret`).

---

## Step 1: Inspect the Host

Check OS, CPU architecture, existing Braid installs, and runtime prerequisites:

- **Linux**:
  ```bash
  uname -sm
  ldd --version | head -n 1
  test -c /dev/net/tun && echo "tun=ok" || echo "tun=missing"
  which braid 2>/dev/null || ls -la /opt/braid/braid 2>/dev/null || true
  systemctl status braid.service --no-pager 2>/dev/null || true
  ```
- **macOS**:
  ```bash
  uname -sm
  sw_vers
  which braid 2>/dev/null || true
  ```
- **Windows (PowerShell)**:
  ```powershell
  [System.Environment]::OSVersion.VersionString
  $env:PROCESSOR_ARCHITECTURE
  Get-Command braid -ErrorAction SilentlyContinue
  ```

If Braid is already installed and running, ask whether the user wants to **upgrade**, **pair another device**, or **diagnose** it before changing anything.

---

## Step 2: Download & Verify Braid (or Build from Source)

### 2A. Official Release Binary (Preferred)

Query the latest release tag (currently `v0.1.0` or newer) and download the matching package plus `SHA256SUMS`:

| Platform | Asset pattern | Notes |
| --- | --- | --- |
| Linux x86_64 | `Braid-<ver>-linux-x64.tar.xz` | Requires glibc 2.39+ |
| macOS Apple Silicon | `Braid-<ver>-macos-arm64.zip` | Ad-hoc signed (not notarized) |
| Windows x64 | `Braid-<ver>-windows-x64.zip` | Includes `wintun.dll` |
| Android ARM64 | `Braid-<ver>-android-arm64.apk` | Install on phone (test signature) |

Example on Linux x86_64:
```bash
TAG=$(curl -fsSL https://api.github.com/repos/dengjzy/braid/releases/latest | sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p' | head -n 1)
TAG=${TAG:-v0.1.0}
VER=${TAG#v}
BASE="https://github.com/dengjzy/braid/releases/download/${TAG}"
ASSET="Braid-${VER}-linux-x64.tar.xz"

mkdir -p "$HOME/.local/share/braid-download" && cd "$HOME/.local/share/braid-download"
curl -fLO "${BASE}/${ASSET}"
curl -fLO "${BASE}/SHA256SUMS"
grep " ${ASSET}\$" SHA256SUMS | sha256sum -c -
tar -xf "${ASSET}"
```

**Always verify the SHA-256 checksum** (`sha256sum -c` on Linux, `shasum -a 256 -c` on macOS, `Get-FileHash -Algorithm SHA256` on Windows) before executing the binary.

### 2B. Build from Source (Fallback for Older glibc, Linux ARM64, or Latest `main`)

Requires Rust toolchain (`cargo`), `protoc`, and C compiler:
```bash
git clone https://github.com/dengjzy/braid.git
cd braid
CARGO_PROFILE_RELEASE_STRIP=symbols CARGO_PROFILE_RELEASE_OPT_LEVEL=s \
  cargo build --release --locked -p braid-cli --features embedded --bin braid
# Output binary: target/release/braid
```

---

## Step 3: Initialize & Start Braid

### Option A: Interactive Desktop Launch (Fastest for Trying Out)
- **Linux**: `bash start.sh` (from extracted archive)
- **macOS**: open `Start.command`
- **Windows**: open `Start.cmd`

Choose **1** for full system TUN virtual network (requires admin privileges), or **2** for management/pairing only (no TUN).

### Option B: CLI & Background Service (Linux / macOS)
1. Initialize a fresh identity and config (skip if `braid.yaml` already exists):
   ```bash
   braid init --config "$HOME/.config/braid/braid.yaml"
   braid check-config --config "$HOME/.config/braid/braid.yaml"
   ```
2. Run in foreground for testing:
   ```bash
   braid up --config "$HOME/.config/braid/braid.yaml" --no-open
   ```
   (Add `--no-tun` if testing without root/TUN privileges.)
3. Or install as an always-on system service (ask the user before `sudo`):
   ```bash
   sudo install -m 0755 ./braid /opt/braid/braid
   sudo /opt/braid/braid install --config "$HOME/.config/braid/braid.yaml"
   ```

Verify the local panel is reachable:
```bash
curl -fsS http://127.0.0.1:7735/api/status
```

---

## Step 4: Pair Devices & Verify Connectivity

1. Open the local web panel at `http://127.0.0.1:7735/` (or use `braid invite` / `braid join` / `braid pair`).
2. Generate a one-time invitation (QR code or text, valid for 3 minutes) on one device and scan/import it on the second device.
3. Ask the user to verify the **6-digit confirmation code** on both devices and click approve.
4. Confirm real reachability (do not assume an overlay IP alone means connected):
   ```bash
   braid status
   braid ping <peer-name>
   braid explain <peer-name>
   braid components --json
   ```

---

## Step 5: Check Logs & Diagnose Issues

### 1. Service Logs (Persistent)
Braid writes structured logs to `stderr` with default filter:
`braid_core=info,braid_direct=info,braid_cli=info,warn`

- **Linux systemd** (persisted in `/var/log/journal`):
  ```bash
  journalctl -u braid.service --since "1 hour ago" --no-pager
  journalctl -u braid.service -f
  ```
- **Increase verbosity temporarily for deep debugging**:
  Set `RUST_LOG=braid_core=debug,braid_direct=debug,warn` (or create `/etc/systemd/system/braid.service.d/70-logging.conf` with `[Service]` + `Environment=RUST_LOG=braid_core=debug,braid_direct=debug,warn`, then `sudo systemctl daemon-reload && sudo systemctl restart braid.service`).

### 2. Key Log Events to Look For
- `braid engine started` — node name, overlay IP, peer count, lazy mode, exit status
- `channel starting` / `channel ready` / `channel unavailable` / `channel isolated` — embedded channel lifecycle and retry errors
- `session established` — authenticated crypto handshake completed on a link
- `route switched` — primary path change (`old`, `new`, `reason`, `detection_ms`)
- `STUN mapping discovered` — public UDP mapping learned
- `DERP dial failed` / `DERP session ended` — relay connectivity issues
- `exit node updated` — exit routing/proxy transitions

### 3. Live Runtime Snapshots (Loopback Panel & CLI)
```bash
# Local HTTP panel (requires loopback Host header; curl sets it automatically)
curl -fsS http://127.0.0.1:7735/api/status
curl -fsS "http://127.0.0.1:7735/api/events?limit=50"
curl -fsS http://127.0.0.1:7735/api/components

# CLI diagnostics (uses admin Unix socket / named pipe)
braid status --json
braid components --json
braid events --limit 50
braid explain <peer-name>
braid doctor
```

When reporting an issue, redact public IPs, tickets, and credentials, and include: OS/arch, commit or release tag, relevant `journalctl` lines, and `status` + `components` + `events` output.
