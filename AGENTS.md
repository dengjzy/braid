# AGENTS.md — Braid Repository Guide

Instructions for AI coding and operations agents working inside the Braid repository.

## Architecture Overview

Braid runs as a single desktop process with six embedded channel libraries (`Direct`, `Tailscale`, `NetBird`, `ZeroTier`, `EasyTier`, `VNT`). See `docs/SINGLE_PROCESS.md` and `docs/COMPONENTS.md`.

- `crates/braid-core`: Routing (`link_router.rs`), shared quality scoring (`scoring.rs`), crypto sessions (`crypto.rs`), actor engine (`engine.rs`, `engine/`), pairing/tickets (`pairing.rs`, `ticket.rs`), exit node/proxy (`exit_node.rs`, `exit_proxy.rs`), update system (`update/`, `update_server.rs`), loopback WebUI (`webui.rs`).
- `crates/braid-cli`: Binary-only crate (`braid`) for node lifecycle (`up`, `desktop`, `install`, `init`, `status`, `events`, `components`, `explain`, `ping`, `doctor`, `pair`, `release`).
- `crates/braid-direct`: Dual-stack UDP transport with Linux `IP_PKTINFO` interface pinning and macOS `bind_to_interface`.
- `crates/braid-proto`: Wire format, 2048-slot replay window, packet classification.
- `crates/braid-mobile` & `mobile/android`: Mobile FFI/JNI bridge and Android `VpnService` (`mobile/android/src/Tunnel.java`).
- `webui/`: React panel compiled and embedded into `crates/braid-core/src/webui_page.html` (verified by `webui::embedded_panel_matches_build_input`).
- `site/`: Static GitHub Pages site (`https://dengjzy.github.io/braid/`), deployed from `main` by Publication checks after validation.

## Viewing Logs & Live Runtime State

When debugging a running Linux node (`braid.service`):

```bash
# Persistent service logs (systemd journal)
journalctl -u braid.service --since "1 hour ago" --no-pager
journalctl -u braid.service -f
systemctl status braid.service --no-pager

# Live loopback panel snapshots (must send a loopback Host header)
curl -fsS http://127.0.0.1:7735/api/status
curl -fsS "http://127.0.0.1:7735/api/events?limit=50"
curl -fsS http://127.0.0.1:7735/api/components
```

- **Default log filter**: `braid up` and `braid desktop` default to `braid_core=info,braid_direct=info,braid_cli=info,warn` when `RUST_LOG` is unset (`crates/braid-cli/src/main.rs`).
- **Debug verbosity**: Override with `RUST_LOG=braid_core=debug,braid_direct=debug,warn` (for `braid.service`, edit `/etc/systemd/system/braid.service.d/70-logging.conf`, then reload and restart).
- **Logging rules when adding code**:
  - Log **state transitions** (`info!` / `warn!` / `error!`): engine start, channel start/ready/sleep/retry/quarantine, session established, route switch, exit updates, STUN discovery, relay errors.
  - Never add `info!`/`warn!` on the per-packet hot path.
  - Never log private keys, invite codes/tickets, auth tokens, or provider credentials.

## Build & Test Commands

Always pass `--locked`. Note that full `braid-core` tests require `--features embedded`, and `braid-cli` has only a binary target (`--bins`, not `--lib`):

```bash
# Unit tests
cargo test --locked -p braid-direct
cargo test --locked -p braid-mobile
cargo test --locked -p braid-core --features embedded --lib
cargo test --locked -p braid-cli --bins

# Key integration tests
cargo test --locked -p braid-core --features embedded --test webui_api --test exit_node --test mesh_sync --test embedded

# Full embedded release binary (matches production packaging)
CARGO_PROFILE_RELEASE_STRIP=symbols CARGO_PROFILE_RELEASE_OPT_LEVEL=s \
  cargo build --release --locked -p braid-cli --features embedded --bin braid
```

If editing `mobile/android/src/Tunnel.java`, verify compilation with `javac -Xlint:all -encoding UTF-8 --release 11 -cp <android.jar>` when an Android SDK is present.

## Reproducing and fixing a reported problem

See [docs/TESTING.md](docs/TESTING.md) for the case matrix, prerequisites, and handoff template. Run `python3 tests/agent.py --list` to see stable IDs.

- Record the failing behavior and reproduce the narrowest case, for example `python3 tests/agent.py UB-ROAM --json`. Keep pre-existing work intact. Treat a blocked environment separately from a failed assertion.
- Identify whether the problem belongs to production code, the fixture, or the environment. Capture a regression, make a focused fix, rerun the same case and adjacent cases, then run `python3 tests/agent.py full --json`. Use `quick` during iteration. Report the before/after evidence and any blocked or unverified coverage.
- Use the runner's isolated Linux lab and disposable identities. Preserve assertions, namespace guards, and cleanup. Live provider registrations and native platform tests require separate test environments and authorization. Keep secrets and raw node output out of reports.

## Publication checks

See [docs/PUBLICATION.md](docs/PUBLICATION.md) before changing dependencies, packaging or release assets. Use a repository-local GitHub noreply identity. Check staged files with `python3 -B tests/publication.py --pre-commit` and the committed history with `python3 -B tests/publication.py --history`. Run the strict license check for affected targets. Keep private state, build outputs and unrelated Git histories out of public branches.

## Security & Maintenance Invariants

- **WebUI (`webui.rs`)**: Preserve loopback `Host` validation on all routes, same-origin `Origin` and non-`cross-site` `Sec-Fetch-Site` checks on `/api/*`, `Content-Type: application/json` on mutating endpoints, connection limits, and read/write timeouts.
- **Private files**: Always write `braid.yaml` and `identity.key` atomically with `0o600` permissions on Unix.
- **Public setup skill**: Keep `SKILL.md` (repo root) and `site/SKILL.md` identical whenever updating installation, pairing, or diagnostics instructions.
