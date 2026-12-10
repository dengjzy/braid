# Native Windows and Lazy Channels live test report

## Lab and scope

Tests ran on December 10, 2026 from `feat/windows-support`, stacked on
`feat/lazy-channels` at `00f2faf`. The Windows node `win-vm` ran natively on
`DELL-VM`, Windows 11 Pro for Workstations build 26200, with artifacts staged in
`C:\braid-lab`. Its Braid overlay was `10.173.0.40/16`. The Ethernet interface
retained `192.168.122.176/24`, and the Windows MCP process retained PID 23924.
Clash Meta's `Meta` adapter remained active at `198.18.0.1/30`, with its default
IPv4 route via `198.18.0.2` at route metric 0.

The Linux peer used the branch build in an Ubuntu 24.04 Docker container on
`dell`, with a dedicated network namespace, `NET_ADMIN`, and a TUN device. It used
`10.173.0.20/16` inside that namespace. The existing `braid.service` unit and
configuration were backed up with owner-only access. The test shell could not
authenticate a systemd restart. The second instance ran in the isolated
namespace using the same overlay address as the production node.

## Native Windows implementation

- The supervisor creates a local, per-launch named pipe at
  `\\.\pipe\braid-sc-<pid>-<driver>-<nonce>`, carries the existing NDJSON RPC on
  that pipe, and carries packets on the existing loopback UDP IPC. It cancels a
  pending startup on shutdown and terminates a sidecar that exceeds the graceful
  stop deadline. Windows artifact resolution uses the `.exe` suffix. Sidecars
  run outside the daemon's console so the daemon can stop them through RPC when
  a console interrupt arrives.
- The Windows CLI uses `\\.\pipe\braid-admin` by default and accepts local custom
  pipe names through `--admin-sock`. The pipe allows the daemon's account,
  LocalSystem, and elevated administrators. Default and custom pipes both worked
  on the VM. Windows runs the node in the foreground with `braid up` and handles
  Ctrl+C and Ctrl+Break. Linux and macOS retain their service commands and Unix
  signals.
- Windows hosts synchronization uses `%SystemRoot%\System32\drivers\etc\hosts`,
  with `C:\Windows` as the default root. The first live replacement changed
  the owner, group, and DACL. The implementation now stages the file in the
  same directory, copies and verifies those security fields, and atomically
  renames the file. The VM retest confirmed the managed entry appeared with
  an identical descriptor. Ctrl+Break exited with code 0 and restored the
  exact original bytes and descriptor. Component RSS uses the Windows
  process working set.
- The first live Wintun startup failed with Windows error 87 because `tun-rs`
  applied the configured 1200-byte MTU to both IPv4 and IPv6. The Windows builder
  now keeps the configured IPv4 MTU and sets IPv6 to at least 1280 bytes. The
  working adapter was `braid0`, with the `10.173.0.0/16` route assigned to it.
  The overlap tests cover Meta, loopback, and IPv4 link-local ranges.
- Core supplied the EasyTier credential-file content under an unexpected RPC
  property, which broke embedded EasyTier startup. The mapping now uses the
  property the embedded driver expects and has a regression test.
- On the live Tailscale DERP path, Braid's diagnostic probes could measure an
  RTT above 600 ms while the router discarded its first probe after 500 ms and
  marked the path `Suspect` or `Down`. An unmeasured path now has a one-second
  deadline, including when its classification is still unknown. After the first
  sample, the router uses the existing `max(500 ms, 3 × RTT)` deadline. The
  regression verifies that a 650 ms first sample is retained.
- Symmetric replacement can send a Wake for a standby already running locally
  for another peer. The new two-peer regression verifies that the affected peer
  receives a proactive Wake even though the leader does not need to start a
  second local process. This case was found during the multi-peer review.

## Windows artifacts

The Rust executables targeted `x86_64-pc-windows-gnu` with MinGW GCC 13. Go
sidecars used Go 1.27.4 with `GOOS=windows`, `GOARCH=amd64`, and `CGO_ENABLED=0`.
EasyTier's protobuf build used `protoc` 3.21.12.

| Artifact | Build and VM evidence |
| --- | --- |
| `braid.exe` | Release cross-build. Native Wintun, admin RPC and bidirectional overlay data tested. |
| `wintun.dll` | Official amd64 Wintun v0.14.1, staged beside `braid.exe`. [Wintun distribution](https://www.wintun.net/) |
| `braid-ts.exe` | Tailscale v1.106.4. Native self-test, Go named-pipe and IPv4/IPv6 UDP IPC tests, and live underlay passed. |
| `braid-nb.exe` | NetBird v0.85.0. Native self-test, Go named-pipe and IPv4/IPv6 UDP IPC tests, and live underlay passed. |
| `braid-et.exe` | Embedded EasyTier v2.6.4. MinGW delay-loads `Packet.dll` for the fallback adapter-enumeration path. The native self-test and live lab TCP underlay passed with no Npcap driver installed. |
| `braid-vnt.exe` | Embedded release cross-build and native self-test passed. Live VNT registration and traffic were outside this run. |
| `braid-zt.exe` | The Windows stub built. The embedded ZeroTier loader is Unix-only, so no live Windows ZeroTier overlay was available. |

## Resident Windows baseline with Meta active

The node ran with `lazy.mode: off`. The `braid0` adapter and its connected
`10.173.0.0/16` route coexisted with `Meta` and its default route. The Windows
network profile was Public. Linux-to-Windows ICMP received 0 of 5 replies before
adding a narrow inbound ICMP rule for the Braid subnet, then 5 of 5 replies with
a mean RTT of 1.164 ms. Windows-to-Linux ICMP, bound to the Windows overlay
source address, received 4 of 4 replies at 0–1 ms. Five Braid probes succeeded
at a mean 0.64 ms. A Windows request returned an HTTP body served from Linux,
and a Linux TCP connection returned a responder body served from Windows.

## Per-channel probes with Braid direct disabled

Each direction ran eight application-level Braid probe rounds per endpoint.
RTTs are the means of replies received. The Windows and Linux measurements are
separate runs.

| Underlay path | Windows → Linux | Linux → Windows |
| --- | --- | --- |
| EasyTier over the lab TCP connection | 8/8, 0% loss, 2.29 ms | 8/8, 0% loss, 1.44 ms |
| NetBird, classified direct | 8/8, 0% loss, 3.96 ms | 8/8, 0% loss, 2.93 ms |
| Tailscale DERP through Meta, IPv4 endpoint | 7/8, 12.5% loss, 614.37 ms | 7/8, 12.5% loss, 674.28 ms |
| Tailscale DERP through Meta, IPv6 endpoint | 8/8, 0% loss, 611.79 ms | 6/8, 25% loss, 625.11 ms |

EasyTier showed Braid's default `direct` path label. The adapter supplied no
EasyTier-specific classification, and the configured lab underlay used TCP.
Connections from Linux to both public EasyTier relay endpoints on port 11010
timed out during setup. [EasyTier public-node documentation](https://doc.easytier.cn/en/guide/network/networking-without-public-ip.html)

NetBird control connections appeared on Meta's
`198.18.0.1`. The NetBird data path was classified direct. Proxy traversal of
NetBird overlay datagrams remains unverified. Tailscale exercised
the non-LAN DERP route through Meta. Tailscale discovery also returned two
unsuccessful endpoints associated with the production `dell` node's duplicate
upstream name. The table uses the pinned endpoints of the isolated peer.

### Initial forced sidecar exit

Before the router's first-RTT fix, terminating the Windows primary EasyTier
process during continuous ICMP produced 17 replies out of 19 requests, with two
timeouts. At that instant neither backup was usable. The router recorded
`SidecarOffline`, then `LinkAvailable` on the replacement EasyTier process about
1.108 seconds later. In this run the supervisor's restart restored traffic.

## Lazy Channels on Windows

### Go memory diet

Both runs used resident mode with all three overlay sidecars and Braid direct
disabled. The table uses the median of three PowerShell samples about half a
second apart. The diet run started a fresh set of sidecars and was sampled
approximately 50 seconds after launch. The resident baseline was sampled later
in its run. These are working-set and private-memory snapshots of the real
processes, with no attempt to normalize traffic or garbage-collection timing.
The configured Go settings were `GOGC=25` and `GOMEMLIMIT=32MiB`.

| Windows process | Working set off → on | Private memory off → on |
| --- | --- | --- |
| `braid-ts.exe` | 38.94 → 36.12 MiB (−7.3%) | 59.98 → 56.53 MiB (−5.8%) |
| `braid-nb.exe` | 79.52 → 61.45 MiB (−22.7%) | 94.95 → 76.04 MiB (−19.9%) |
| Both Go processes | 118.46 → 97.57 MiB (−17.6%) | 154.93 → 132.56 MiB (−14.4%) |

### Asymmetric with a resident Linux peer

Both strategies used `top_k: 2`, `idle_peer_k: 2`, 10 seconds of warmup, 15 seconds
of measurement, 5 seconds of sleep grace, and a 5-minute periodic probe
interval. Windows used its custom admin pipe throughout. Only one challenger
was available, so the runs test both strategies without distinguishing their
multi-challenger concurrency.

- **Staggered.** Windows started with EasyTier and NetBird resident and Tailscale
  asleep. `probe --all` started Tailscale, and the final pair was EasyTier and
  Tailscale. NetBird moved through `stopping` to `sleeping`, `status` printed
  `asleep`, and `Get-Process` confirmed its exit. Aggregate sidecar working set
  dropped from 121.27 MiB in the sample just before NetBird exited to 56.75 MiB
  after the probe finished (53.2%). Both tested Tailscale addresses were `Up`
  after the initial-deadline fix, with about 599 ms and 606 ms of measured RTT.
  `wake tailscale` applied a manual hold. `sleep tailscale` reaped that process
  and brought NetBird back as the second resident sidecar.
- **Parallel.** `probe --all` brought the working set of sidecars from 74.37 MiB
  with two processes to 117.37 MiB with three. EasyTier and NetBird kept their
  slots, and Tailscale's process exited when its sleep grace ended. The first
  two-process sample after the exit was 81.59 MiB. A subsequent `wake tailscale`
  spawned a new process. `sleep tailscale` arrived during startup, and the new
  process exited. Both `components` and `status` reported it asleep.

### Symmetric lease and proactive replacement

Both ends used symmetric mode, staggered probing, `top_k: 2`, `idle_peer_k: 2`,
and disabled rendezvous. The Windows lease leader preferred EasyTier and
NetBird. Linux started with a preference for EasyTier and Tailscale. Linux
reported `lease:win-vm` for EasyTier and NetBird. Windows reported `peer:dell`
for the same pair. Tailscale was `asleep` and absent from the process lists on
both operating systems before the fault.

The first attempt blocked the Windows EasyTier executable and terminated its
process. NetBird went down at about the same time. Both peers reported a panic
hold before NetBird resumed and Windows received 35 of 40 ICMP replies. This
attempt did not isolate a one-channel failure.

For the repeat, a rule inside the Linux test namespace blocked the EasyTier TCP
connection for 36 seconds. NetBird was the only healthy link when replacement
ran. Windows started Tailscale with `replacement:dell` and Linux, the lease
follower, started it with `wake:win-vm`. Both starts were observed about 13.2
seconds after the fault. The peers then agreed on NetBird and Tailscale and
reaped EasyTier. Neither peer entered panic in this run.

Continuity was imperfect. NetBird briefly went `Suspect` around the time
EasyTier was cut. Windows received 32 of 37 ICMP replies and Linux received 137
of 171. Windows routed through NetBird before the Wake and continued to use it
while both Tailscale processes started. This verifies the surviving-link Wake
and lease transition, with losses in the continuous ping runs.

A controlled repeat used Tailscale as the Windows primary, EasyTier as the
backup, and NetBird asleep on both ends. A 250 ms delay applied only to the
EasyTier TCP carrier in the isolated Linux namespace kept the route choices
observable. The setup briefly withheld EasyTier to establish Tailscale as the
primary, then verified EasyTier was up before the fault. Windows terminated the
primary Tailscale process and blocked its executable's outbound packets. The
router switched to EasyTier in the same sidecar-offline event. EasyTier carried
the remaining Windows ICMP run without a missed reply. The two Windows timeouts
in the 39-of-41 total occurred during setup, before the primary was cut. Linux
received 214 of 216 replies. Both ends started the standby NetBird process
about nine seconds after the fault with `replacement:dell` on Windows and
`wake:win-vm` on Linux. NetBird had yet to become a usable path by the end of
that fault window. The earlier repeat demonstrated the subsequent lease
transition.

### Bilateral silence and panic recovery

A fresh symmetric run again leased EasyTier and NetBird and left Tailscale
asleep on both ends. Windows added outbound block rules scoped to the two
active sidecar executables and terminated both processes in the same fault
step. The rules stayed in place through recovery. Braid direct and rendezvous
were disabled. The configured silence threshold was three seconds.

| Observation | Time after the fault marker |
| --- | --- |
| Windows reported its peer in panic with no primary | 3.1 s |
| Linux started Tailscale with a `panic:win-vm` pin | 3.4 s |
| Windows started Tailscale with a `panic:dell` pin | 3.6 s |
| Windows router selected Tailscale | 12.9 s |
| Linux observed Tailscale as its only usable driver | 13.9 s |

Both sides started the sleeping driver while their observations showed no
available signaling link. ICMP replies resumed over Tailscale while both fault
rules were still in force. The Windows run received 34 of 45 replies, and the
Linux run received 133 of 195. Windows observed reply RTT up to 828 ms over the
whole sequence. A later daemon shutdown timed out waiting for one sidecar's
graceful stop, returned an error, and reaped the remaining lab processes.

## Build and test verification

- `cargo fmt --all --check`, `cargo test --workspace`,
  `cargo clippy --workspace --all-targets`, and
  `cargo check --workspace --target x86_64-pc-windows-gnu` passed. Windows-target
  Clippy also passed. Cargo continued to report two existing unused manifest
  dependencies in `braid-proto`.
- All 43 Rust core unit tests passed natively on DELL-VM. This included the
  protected-DACL regression for the hosts-file replacement.
- The Linux workspace integration suite used the Linux Tailscale and NetBird
  executables in their ignored module `bin/` directories. The production copies
  identified as the same versions as the Windows builds.
- Tailscale and NetBird Go suites passed on Linux and on DELL-VM. Standalone
  release tests and Clippy passed for EasyTier, VNT, and ZeroTier on Linux,
  with the existing live VNT-server test ignored. EasyTier's two-process
  fixture now uses IPv6 loopback for its carrier to exercise embedded IPv4
  packet forwarding without binding a physical IPv4 interface.

Final artifact hashes matched between the Linux staging directory and DELL-VM.

| Artifact | SHA-256 |
| --- | --- |
| `braid.exe` | `ea9e05a0c063994ac37fa9ef29f06895c7e1b755059379192f296f76a6a6043a` |
| `wintun.dll` | `e5da8447dc2c320edc0fc52fa01885c103de8c118481f683643cacc3220dafce` |
| `bin/braid-et.exe` | `bb1193ac0a2516f52bf483ade60a6e796fa22142a655e5a936e13cc688e1f007` |
| `bin/braid-nb.exe` | `950eaa36222ee38b2de654d03d29f1425a0e3b8920eb088b011fdcbe910344a4` |
| `bin/braid-ts.exe` | `4bc1a5ea4f29408faf6a27b87aa316626bae50a84b3f12de17eb94621c2c85d9` |
| `bin/braid-vnt.exe` | `ed10956ecf75872995245751c6a56953e94552af9497016f8862ca15b6505c60` |

## Final lab state

- **`dell`.** The production configuration and unit matched their backups, and
  the service retained its original executable path. The system journal
  recorded a production restart at 18:27:32 local time outside the lab
  procedure. The service was active at final check. Fused probes to `mac`
  succeeded 5 of 5 at 1.46 ms mean RTT, and `ubuntu` succeeded 5 of 5 at 0.84 ms.
  The test namespace, its traffic-control rules, the local EasyTier forwarder,
  and the temporary binary-transfer HTTP server were removed or stopped.
- **DELL-VM.** The Windows executables and Wintun DLL remain in `C:\braid-lab`.
  The test daemon, sidecars, temporary configuration, local credentials,
  temporary state, and Braid firewall rules were removed. `Meta` retained its
  IPv4 address and default route. Ethernet retained `192.168.122.176/24`, and
  the original Windows MCP process still listened on port 8000. Upstream
  overlay service registrations were outside local cleanup.
