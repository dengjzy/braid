# Braid

[实验版按凭据启动通道](CLOUD.md)

[按通道构建与精简版使用说明](CHANNEL_PROFILES.md)

Braid gives each node one overlay IP and runs **one long-lived networking
process per desktop node**. Direct, Tailscale, NetBird, EasyTier, VNT and
ZeroTier are channels inside that process. Each can start, sleep and stop
independently. Braid can duplicate selected packets over two paths, discard
duplicates and switch paths when another route is usable. A process failure
can affect every channel.

## Build the desktop release

To create a complete single-binary desktop download with the system browser,
use the [archive and size check](SIZE.md). This packages all six channels,
the inline panel, launchers, notices and offline guides. A clean Git build
also exports the matching source archive beside the desktop download.
Follow the [relinking guide](RELINKING.md) for replacement builds and
external dependency sources. The optional Rune client builds separately.
After UI changes run `pnpm --dir webui build` first. Verify the embedded
page with `python3 tests/agent.py UB-UI --json`.

From this directory on x86-64 GNU/Linux, build the CLI with its linked engines
or assemble a release directory for Linux or Windows x64.

```sh
cargo fetch --locked
cargo build --locked -p braid-cli --features embedded --bin braid
bundle/build.sh
bundle/build.sh --target x86_64-pc-windows-gnu
```

The build needs Rust, a C toolchain, GNU patch and `protoc`.
Packaging also uses Bash, binutils and Python 3. The Windows build needs the
Rust GNU target and MinGW-w64 POSIX. Both bundle commands honor
`CARGO_TARGET_DIR` and write `dist/braid-<version>-<os>-amd64/`. The only
executable is `bin/braid` or `bin/braid.exe`. Check its size and SHA-256
against `manifest.lock`. Check glibc compatibility on the target Linux host.
Windows system TUN needs Wintun. The ZeroTier channel runs in Rust inside Braid. See [tested scope and build options](CLOUD.md).

See [desktop architecture](SINGLE_PROCESS.md) for runtime diagnostics, [channel profiles](CHANNEL_PROFILES.md) for smaller builds and [updating Braid](UPGRADING.md) for package verification. Cargo builds embed the checked-in web page. After editing the panel, run `pnpm typecheck`, `pnpm test` and `pnpm build` in `webui/`, then rebuild the executable.

For Apple Silicon, run `cargo build --locked -p braid-cli --features embedded --bin braid --release` on the Mac. Start the resulting binary with `braid desktop`. The Windows release archive includes Wintun. For a local Windows build, provide the official x64 Wintun DLL beside the executable for system tunnel mode.

For regression checks, see [local cases and the isolated Linux lab](TESTING.md).

## Repository layout

- `crates/braid-proto` defines the wire frames, shared driver models, replay window and packet classifier.
- `crates/braid-core` owns the packet device, encryption, sessions, routing, channel lifecycle, local panel and exit policy.
- `crates/braid-netbird` implements NetBird ICE and relay transport in Rust. See [limits](CLOUD.md).
- `crates/braid-native` uses the EasyTier, VNT and ZeroTier libraries in `crates/braid-{et,vnt,zt}`.
- `crates/braid-cli` provides the node runner and management commands in one executable.
- `webui/` builds the HTML included in the executable. `bundle/` contains the release script and manifest template.

For a Linux deployment with glibc 2.36 or newer and a compatible linker, use `BRAID_PACK_RELR=1 bundle/build.sh` to pack relative relocations. This does not lower the minimum glibc version required by the other dependencies. The Ubuntu 24.04 trial binary requires glibc 2.39. Windows bundles default to Rust size level z and Linux bundles use s.

## Desktop launcher

Run `braid desktop` to create or reuse a local profile. Use `--profile DIR` to select a separate directory. Desktop mode opens the local panel on loopback and chooses another free port if 7735 is busy. Check the terminal for its address.

- `braid desktop --mode check` initializes missing files and checks the configuration offline.
- `braid desktop --mode panel` runs the engine without a system TUN. Applications cannot use the overlay interface in this mode.
- `braid desktop --mode network` requires system networking privileges and the platform TUN driver.

The normal `braid up` command retains its explicit port behavior.

## Connect two new nodes

Use a separate, empty directory on each machine. The example assumes a Direct
UDP address on the first host that the second host can reach. Substitute that
address for `192.0.2.10` and use unused overlay IPs.

For automatic desktop setup, run `braid init` in an empty directory. This generates a private identity, a hostname with a short suffix and a random 10.173.x.y address. Confirm address uniqueness before connecting. The packaged Start.cmd and start.sh launchers do this automatically and reuse the profile on subsequent starts. To select a name and address explicitly, use `braid init --name nas --ip 10.173.0.10`. Skip manual configuration and keygen if you used init.

For manual setup on **nas**, save this minimal `braid.yaml` beside the identity file.

```yaml
node: nas
overlay:
  cidr: 10.173.0.0/16
  ip: 10.173.0.10
```

```sh
braid keygen --out identity.key
braid doctor --config braid.yaml
braid invite --config braid.yaml --endpoint 192.0.2.10:7733
```

On **laptop**, replace the quoted placeholder with the ticket from nas.
The first join creates a configuration and key, then prints a reply ticket.

```sh
braid join '<ticket-from-nas>' --config braid.yaml --name laptop --ip 10.173.0.40
braid doctor --config braid.yaml
```

Back on **nas**, import the reply to complete the exchange. Exchange tickets
only with the intended peer. Keep both private key files local.

```sh
braid join '<reply-from-laptop>' --config braid.yaml
```

On each node, run `braid up --config braid.yaml` with permission to create
the system TUN and manage the configured network settings.
Restart a running node to load CLI edits. Importing a ticket again adds
new Direct addresses and preserves existing addresses, other underlays,
notes and tags. Remove obsolete endpoints in the management panel.

## Check reachability and backup paths

Run these commands on laptop with access to the running daemon's admin socket.

```sh
braid status
braid components --json
braid ping nas --count 3
braid explain nas
braid explain nas --json
```

- `braid doctor --config braid.yaml --json` checks settings, identity and enabled
  channels offline. It returns 1 on failed checks and 0 for success or warnings.
- `braid status --json` reports the process PID and, when available, resident
  memory. `braid components --json` reports channel lifecycle, local counters
  and errors. A running channel alone does not establish peer reachability.
- `ping` measures individual paths and the fused probe. A sleeping path, missing
  session, local send failure or missing route is excluded from the reply count.
- `explain` predicts the next 96-byte IPv4 packet assuming it is classified as
  small interactive traffic. The simulation sends nothing. It reports the
  candidate backup, RTT difference, loss and per-peer egress limit. A transfer
  to the same peer can suppress interactive duplication while probes still work.
  Measure SSH separately if that is the workload you need to protect.

The example enables Direct only. Configure another reachable path on both
machines and check that two paths are online before testing failover. Two
addresses can share an underlying network or process and fail together.

`braid up` serves a local management panel at `127.0.0.1:7735`. It can change
configuration and credentials. `--no-ui` disables the panel and `--no-open`
keeps it from opening a browser. To keep notes and tags local while still
discovering peers, set `mesh.sync_metadata` to `false` and restart the node.
Previously shared copies remain on other machines.

## Check which traffic uses an exit node

The overview and network settings share one exit selector. Choose a mode
and, where applicable, a peer. Selecting a peer on its card opens a preview.
**Apply changes** sends the whole selection in one request. The current path
stays visible while editing. Changes to the live selection discard the draft.

- **本机出网 (local)** removes the Braid exit. Other VPNs and system proxies
  keep their settings. Remove any Braid proxy address you entered in an app.
- **指定应用 (application proxy)** leaves system routes and proxies alone.
  Set the app's HTTP or SOCKS5 proxy to the *bound* address shown in the
  panel. A busy port can cause this to differ from the configured address.
- **全局 IPv4 (system IPv4)** changes IPv4 routing and leaves IPv6 alone.
  This mode requires a system TUN device. The LAN setting and peer are
  applied together. Other VPNs and more specific routes can take priority.

Sharing your own node as an exit is controlled separately in network
settings. Turn sharing off before choosing a remote exit. Of the two desktop
targets, only Linux supports Braid's system IPv4 exit routes and exit
sharing. Installing Wintun on Windows does not add exit routing.

To start one proxy-aware program in application mode, run this on the
machine running the Braid daemon.

```sh
braid via -- curl -I https://example.com
```

Use `braid via --admin-sock PATH -- PROGRAM [ARGS...]` for a custom admin
socket. The launcher checks for an advertised exit, a live session, an
active primary path and a bound loopback proxy before starting the program.
It sets HTTP_PROXY and HTTPS_PROXY to the HTTP proxy and ALL_PROXY to
SOCKS5 with remote DNS, including lowercase variants. It removes NO_PROXY
and no_proxy for that process and its descendants. The parent shell keeps
its environment. Apps that ignore proxy variables can bypass the proxy.
This startup check does not test Internet reachability or enforce traffic
routing for the lifetime of the process.

The panel's manual proxy check opens HTTP CONNECT to `example.com:443` through
that listener. It checks TCP reachability, without sending an HTTP request
to the destination. Check the app's own settings, bypass rules and automatic
proxy selection separately.

In **system IPv4** mode, the manual check queries the OS route for `1.1.1.1`
without sending traffic. The result concerns this destination only. It does
not check DNS, public connectivity, IPv6, or rules specific to an application.

Results are shared across the two panels. A failed probe, conflicting route
or stale status hides the highlighted exit path. Changing the active session,
primary link, or proxy address invalidates the old result. A working proxy
and a different system proxy are reported separately.

If the selected peer goes offline, the proxy stops accepting new tunnels to
that peer. The selection and installed IPv4 routes stay in place until the
peer returns or you disconnect. Disconnect explicitly to remove the Braid
exit routes. Other VPNs and system proxy settings are left unchanged.

## Licensing

Braid's own code uses [MIT](../LICENSE). The standard six-channel
`embedded` profile statically links EasyTier under LGPLv3. Keep the
[third-party notices](../THIRD_PARTY_NOTICES.md) and the matching source
available. See [channel profiles](CHANNEL_PROFILES.md) for optional builds.

For each target run the offline dependency check after fetching the locked
dependencies. Keep the generated material with the corresponding archive.

```sh
mkdir -p target
python3 -B bundle/dependencies.py --strict --profile embedded --target x86_64-unknown-linux-gnu \
  --output target/CARGO-DEPENDENCIES.tsv --notices target/THIRD-PARTY-LICENSES.txt
```

The strict check stops on incomplete runtime notices for the selected
target and feature set. For a separate source export run
`python3 -B bundle/relink.py --output ../source-check` from the clean
release checkout. Add `--verify` to rebuild the host executable with a
modified EasyTier marker. Review native assets and test actual execution
on each target before publishing.

Before committing, stage the intended files and run
`python3 -B tests/publication.py --pre-commit` with Python 3.11 or later.
Check committed history with `python3 -B tests/publication.py --history`.
See [publication checks](PUBLICATION.md) for repository-local hooks, CI,
dependency review and the release checklist.
