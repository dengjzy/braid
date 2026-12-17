# Braid change log

## Unreleased

- Select Linux Direct interfaces with authenticated UDP probes without changing the host routing table. Release the socket during channel sleep.
- Shorten Direct probe intervals outside power saving and retry new public candidates. Validate independent STUN transactions and duplicate responses.
- Support Android CLI diagnostics with `--no-tun`. The Android app retains VPN ownership.
- Add experimental flow-based multipath for bulk IPv4 traffic, disabled by default. Set `BRAID_EXPERIMENTAL_MULTIPATH=1` to try it. Fragments of a datagram share a route key.
- Refresh Android VPN paths automatically when Wi-Fi, cellular, capabilities or link properties change, retry failed native refreshes, and keep the service restartable across lifecycle transitions.
- Use one shared quality score and path classification for all six channels, including Direct path types, with deterministic cross-channel tests.
- Show Direct path types and per-relay metrics in the desktop panel. Allow custom backups or automatic relay selection in new invitations.
- Track LAN, public UDP and each DERP origin independently in Direct. Support up to two backup origins per paired peer and reuse connections to the same origin.
- Verify remote pairing respects local STUN choices. On a shared public IPv4, both desktop probes obtained mappings but no public Direct path replied in three UDP trials or the paired Braid test.
- Enable desktop Direct STUN discovery by default, with configurable servers, opt-out and live mapping status independent of pairing and power saving.
- Add a per-device power saving switch in General settings, preserve custom channel policy, and show Direct STUN configuration separately.
- Record per-channel Linux samples and two-host wake, recovery and memory measurements.
- Ask glibc and macOS to reclaim idle allocator pages after channel shutdown, outside the routing task.
- Document a two-device resident-channel profile, its failover tradeoff and memory measurement procedure.
- Reuse an always-on channel on cold start when no peer preference or measured path takes precedence.
- Separate device identity checks from provider registration and per-path reachability during upgrades.
- Define the desktop update trust model, recovery transaction and rolling upgrade acceptance tests.
- Publish Android ARM64 for phones. Keep x86_64 emulator builds for internal testing.
- Show one network process and one Braid package in Settings, including when reading a populated update cache.
- Run desktop channels exclusively as in-process libraries. Remove standalone drivers, process supervision, loopback packet forwarding and individual driver installation.
- Consolidate desktop architecture, channel lifecycle and upgrade guidance around the shipped product. Retire superseded design notes.

## 0.1.0 · First public preview

- Lead the website and both READMEs with platform downloads, startup modes and checksums. Include Wintun in the Windows archive. Mac builds use an ad-hoc signature and Android packages use the existing test certificate.

- Package the R27 pairing and path changes for desktop and Android. Android version code 28.

- Lead with pairing for existing builds. Move the Linux build exercise to docs/CLI_LAB.md and point the website and assistant prompt at the R27 guide.
## 0.1.0-r27.1 · Development preview

- Verify IPv6-only invitation and data exchange under a disposable Linux namespace. Both directions returned 3/3 via ULA. Public IPv6 remains unverified.
- Publish measured R27 results alongside the simulation and update the pairing guide. Desktop to emulator 43/44 selected-path replies, cellular Rust core 37/45. See docs/R27.md for test scope.
- Align the Android and desktop help text with the unified pairing entry. Final web build and 102 UI tests passed. Repacked both Android ABIs.
- Add an isolated Android FFI pairing probe for real-device testing without VPN installation or access to the existing application profile.
- Use the same invite for desktop and mobile. Desktop validates, displays comparison digits and joins without a second ticket. Retain manual ticket import. Offline Dell process pair returned 3/3 probes each direction. 102 web tests passed.
- Fix braid5 QR rendering found by emulator testing. Added format coverage. Web suite passed (102), Android emulator joined via a saved QR and established both Direct and relay.
- Add an English and Chinese Pages site with simulated route changes, a Linux walkthrough, AI setup prompt and FAQ. Chromium checked both languages at 320, 390, 900 and 1440 px.
- Stage an unused address for first-time mobile joins on potential collision. Only commit after authenticated approval and reject concurrent edits. Added a staging regression test.
- Discover IPv6 ULA and global addresses for dual-stack listeners. New mobile profiles use dual-stack UDP. IPv4-only configurations stay unchanged. 91 core tests passed before the mobile default change.
- On route refresh, keep the current DERP session pumping while dialing its replacement. Core suite passed.
- Desktop discovers a relay when generating an invitation. A remembered offline option skips directory and STUN. Typecheck, production build and 102 UI tests passed.
- One signed braid5 invitation now accepts local TCP and DERP with one approval. Android accepts both braid4 and braid5. Core library suite passed.
- Share relay connections by origin and bind incoming traffic to individual peers. Existing single-route profiles remain readable. Core and mobile library tests passed (90 + 1).
- Branch `codex/r27-unified` starts from `e9f0794`. Cargo workspace and Android use the same preview version. Android version code is 27. Wire versions and the iOS build number are independent.
- Record each feature, its compatibility impact and its verification with the corresponding commit. Run `git log --oneline v0.1.0-r26.0..HEAD` for the exact sequence.

## 0.1.0-r26.0 · Baseline

- Tagged the original R26 main commit without changing the published tree. Includes single-process desktop channels, Android LAN and relay invitations, and handover support.

### R28 pressure baseline
- Run `cargo test --locked -p braid-core --lib r28_baseline -- --ignored --nocapture`. For 1,200-byte frames, 100 Mbps at a 200 ms one-way difference and 500 Mbps at 40 ms each advance 2,083 sequence positions. The 2,048-slot window rejected 100/100 delayed frames in both cases.
- In ten simulated seconds, 1,000 small interactive packets yielded 1,000 / 11 / 1 redundant copies with 0 / 1,200 / 12,000 bulk bytes per millisecond. These are planner and replay simulations, not physical throughput or WAN loss measurements.
