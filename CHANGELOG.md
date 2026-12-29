# Braid change log

## Unreleased

- Use Braid consistently in desktop windows, the tray, setup instructions and SDK documentation. Preserve the existing package, command, configuration and protocol identifiers.
- Add the [single-host TCP continuity benchmark](docs/BENCHMARK.md). Run `python3 -B tests/agent.py bench --json` to compare recovery over a local relay with and without added link delay.
- Use the embedded Braid panel for desktop downloads with all six transports. Keep Rune optional, add a Windows notification icon and support the installed YAD tray helper on Linux. Check archive size against the matching v0.1.0 download.
- Keep personal pairing as the default. Add explicit migration, signed managed rosters, owner and administrator roles, revocation, session confirmation, and network-wide return to personal mode. Each device must verify and import the initial roster before sending managed traffic.
- Add `braid membership` for headless administration. Offer an independent opt-in loopback API at `/api/v1` and a standalone Rust SDK for read-only network state.
- Add `python3 tests/agent.py product --json` for managed traffic, local administration, the read API, and the independent client.

- Answer authenticated ZeroTier root challenges during startup. Reuse the previous UDP port on wake when available and reconfirm the return path after a port change.
- Support IPv4 ARP discovery with ZeroTier Ethernet peers while requiring controller-signed address ownership. Add optional isolated ZeroTier One interoperability and renewal tests.
- Honor relay-only mode during peer handshakes and limit repeated ZeroTier address lookups. Accept delayed replies within the active renewal cycle and report controller failures when retrying the channel.
- Reassemble incoming ZeroTier transport fragments before authentication, including replies at the 1380-byte UDP payload limit.
- Share the 16 runtime paths for each peer across enabled channels at startup. At capacity, an authenticated peer can replace a redundant down address on the same non-Direct channel without rewriting its saved addresses.
- Answer a restarted peer's sync request on its new authenticated path once the two-second cooldown expires. Repeated requests in the same session remain rate limited.
- Support custom IPv4 subnets in `braid init --cidr`. Add official enrollment links for NetBird, Tailscale and ZeroTier and validate ZeroTier network IDs in the panel.
- Explain the scope of virtual IP changes and local peer removal in Settings. Distinguish the ZeroTier network port from its outer UDP socket and reject port zero when enabling the channel.
- Limit automatically generated invitation and reply addresses on hosts with many interfaces. Reserve path capacity for channel discovery and roaming.
- Add a local regression runner with JSON results and isolated pairing, LAN changes, virtual IP changes, path failover, upgrade and rollback tests.

- Add rotating, redacted JSONL events, time-limited channel sampling, live peer and TCP checks, a local diagnostics export, and optional loopback Prometheus metrics.
- Check signed, expiring release indexes on demand or on a schedule. Filter packages by version channel, platform, protocol, enabled drivers and release rank. Require an exact digest and explicit confirmation in the panel.
- Verify the running profile and previously reachable peers after a desktop upgrade. Retain the previous program and profile for rollback. New Linux and macOS service installations include a recovery launcher for failed starts.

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
- Use the same invite for desktop and mobile. Desktop validates, displays comparison digits and joins without a second ticket. Retain manual ticket import. Offline Linux process pair returned 3/3 probes each direction. 102 web tests passed.
- Fix braid5 QR rendering found by emulator testing. Added format coverage. Web suite passed (102), Android emulator joined via a saved QR and established both Direct and relay.
- Add an English and Chinese Pages site with simulated route changes, a Linux walkthrough, AI setup prompt and FAQ. Chromium checked both languages at 320, 390, 900 and 1440 px.
- Stage an unused address for first-time mobile joins on potential collision. Only commit after authenticated approval and reject concurrent edits. Added a staging regression test.
- Discover IPv6 ULA and global addresses for dual-stack listeners. New mobile profiles use dual-stack UDP. IPv4-only configurations stay unchanged. 91 core tests passed before the mobile default change.
- On route refresh, keep the current DERP session pumping while dialing its replacement. Core suite passed.
- Desktop discovers a relay when generating an invitation. A remembered offline option skips directory and STUN. Typecheck, production build and 102 UI tests passed.
- One signed braid5 invitation now accepts local TCP and DERP with one approval. Android accepts both braid4 and braid5. Core library suite passed.
- Share relay connections by origin and bind incoming traffic to individual peers. Existing single-route profiles remain readable. Core and mobile library tests passed (90 + 1).
- Cargo workspace and Android use the same preview version. Android version code is 27. Wire versions and the iOS build number are independent.
- Record each feature, its compatibility impact and its verification with the corresponding commit. Run `git log --oneline v0.1.0-r26.0..HEAD` for the exact sequence.

## 0.1.0-r26.0 · Baseline

- Tagged the original R26 main commit without changing the published tree. Includes single-process desktop channels, Android LAN and relay invitations, and handover support.

### R28 pressure baseline
- Run `cargo test --locked -p braid-core --lib r28_baseline -- --ignored --nocapture`. For 1,200-byte frames, 100 Mbps at a 200 ms one-way difference and 500 Mbps at 40 ms each advance 2,083 sequence positions. The 2,048-slot window rejected 100/100 delayed frames in both cases.
- In ten simulated seconds, 1,000 small interactive packets yielded 1,000 / 11 / 1 redundant copies with 0 / 1,200 / 12,000 bulk bytes per millisecond. These are planner and replay simulations, not physical throughput or WAN loss measurements.
