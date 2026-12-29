# Rebuild the six-channel Braid package with a modified EasyTier

Braid's `embedded` profile links EasyTier into the executable on desktop and
into the native library on mobile. You may modify the LGPL portions, reverse
engineer the combined work to debug those modifications, and relink it with a
compatible replacement. Braid's original code is [MIT](../LICENSE). The
[modified EasyTier library](../vendor/easytier/BRAID-CHANGES.md) remains under
[LGPLv3](../licenses/LGPL-3.0.txt), which incorporates
[GPLv3](../licenses/GPL-3.0.txt). Retain the applicable notices and licenses.

The links below refer to the **source tree**. Desktop and Android packages
include `RELINKING.md`, `EasyTier-CHANGES.md`, the `licenses/` directory and
the revision in `SOURCE.md`. On Android these files are in `assets/`.

## Obtain the exact source

1. At the binary download location, get `Braid-source-<full-commit>.tar.gz`,
   the checksums, any listed dependency sources and the target's build notes.
   Compare the full commit with `SOURCE.md`. The matching repository tree is
   also available at `https://github.com/dengjzy/braid/tree/<full-commit>`.
2. Verify the downloaded files against the release checksums from a trusted
   source. With the full set of files in one directory, use `sha256sum -c SHA256SUMS`
   on Linux or `shasum -a 256 -c SHA256SUMS` on macOS.
3. In a new directory, extract the archive using a tool that preserves
   relative symbolic links. The Windows GNU build below runs on Linux.

```sh
# Set REV to the full commit from SOURCE.md.
tar -xzf "Braid-source-${REV}.tar.gz"
cd "Braid-source-${REV}"
test -f vendor/easytier/LICENSE
test -f vendor/easytier-rpc-build/LICENSE
```

The archive includes the tracked application and EasyTier sources, local
patches, manifests, locks, UI inputs, embedded HTML and build scripts. It
does **not** bundle Cargo registry or external Git checkouts. Use the
release's reviewed dependency mirror if provided. Otherwise populate the
cache from the sources pinned in `Cargo.lock` with `cargo fetch --locked`.
Fetch for the whole workspace so host build tools and target dependencies
are available. If an input is missing, request the corresponding source
from the distributor using the release contact. Keep the original lock.

## Change and relink

Use the release toolchain and flags in `SOURCE.md` and the accompanying build
notes. See [build prerequisites](BUILD.md) and [packaging settings](SIZE.md).
Start at the workspace root. Its `[patch]` selects `vendor/easytier` for the
Braid adapter. Building an independent adapter workspace can select a
different source. The six-channel profile enables EasyTier's `wireguard` and
`websocket` features alongside Direct, Tailscale, NetBird, ZeroTier and VNT.

Build once unmodified. Then edit the EasyTier implementation in
`vendor/easytier/` or replace it with a compatible modified copy, preserving
the package version, interface, sibling RPC generator and relative links.
Repeat the same build with a fresh target directory. A simple test is to
assign a distinct string to `EASYTIER_VERSION` in
`vendor/easytier/src/common/constants.rs` and check that it occurs in the
new binary. Keep test builds separate from official packages.

### Linux x64 and Apple Silicon

Install a C/C++ toolchain, Rust, Cargo, `protoc` and the platform tools in
[BUILD.md](BUILD.md). On macOS install Xcode Command Line Tools. In a fresh
shell using the default Cargo target directory, run on the matching host

```sh
export CARGO_PROFILE_RELEASE_STRIP=symbols
export CARGO_PROFILE_RELEASE_OPT_LEVEL=s
cargo build --locked --offline --release -p braid-cli --features embedded --bin braid
```

The executable is `target/release/braid`. On macOS, sign and verify your
modified copy locally before launching it.

```sh
codesign --force --sign - target/release/braid
codesign --verify target/release/braid
```

Run `target/release/braid desktop --profile "$(mktemp -d)" --mode check` for
a disposable offline check. On Linux, `python3 -B tests/agent.py UB-DUAL --json`
additionally exercises the modified library with Direct in an isolated
network namespace. It requires the [Linux test prerequisites](TESTING.md).

### Windows x64

Use an x86-64 Linux host, the Rust GNU Windows target, MinGW-w64 POSIX
C/C++ compilers, binutils including `dlltool`, and `protoc`.

```sh
rustup target add x86_64-pc-windows-gnu
export CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc-posix
export CXX_x86_64_pc_windows_gnu=x86_64-w64-mingw32-g++-posix
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="$CC_x86_64_pc_windows_gnu"
export CARGO_PROFILE_RELEASE_STRIP=symbols
export CARGO_PROFILE_RELEASE_OPT_LEVEL=z
cargo build --locked --offline --release -p braid-cli --features embedded --bin braid \
  --target x86_64-pc-windows-gnu
```

Transfer `target/x86_64-pc-windows-gnu/release/braid.exe` to a separate
directory on the test PC. For system tunnel mode keep the original x64
[Wintun 0.14.1](https://www.wintun.net/builds/wintun-0.14.1.zip) DLL beside
the executable and its license with the package. The six-channel root build
does not enable WinDivert. In PowerShell, from the test directory, run

```powershell
$profileDir = Join-Path $env:TEMP ([guid]::NewGuid().ToString())
.\braid.exe desktop --profile $profileDir --mode check
```

### Run, install or roll back a desktop build

Check the executable and intended platform before installing. For a live
test use the same disposable profile and `--mode panel` on an authorized
test network. The panel can initiate network connections. Use
`--mode network` with the necessary network privileges to test the system
tunnel. Check a real peer exchange over EasyTier and the other enabled
channels. Keep test identities separate.

To install, save the current package and a private backup of the profile.
Keep a recovery path independent of Braid. Stop the old process or service,
place the new executable at its configured path with the same permissions,
then restart and verify connectivity. To roll back, stop the new process,
restore the saved package and any required compatible state, and restart.
For managed installations see [the upgrade guide](UPGRADING.md).

### Mobile

The Rust mobile target also links the modified EasyTier. Follow
[MOBILE_RELEASES.md](MOBILE_RELEASES.md) for the SDKs and prerequisites.
After editing the library, run the relevant platform command from the root.

```sh
rustc --edition 2021 mobile/release.rs -o /tmp/braid-release
# Android ARM64
/tmp/braid-release android
# iOS on a Mac
/tmp/braid-release ios
```

Android also needs the pinned ZXing Core JAR checked by
`mobile/android/build.sh`. When rebuilding from an extracted archive, leave
`BRAID_ANDROID_KEYSTORE` unset and use a local Android debug keystore.
Install the signed preview on a test device or emulator. The script's
release signing mode requires a clean Git checkout and your own key. Different signing identities can prevent an
in-place update. Use a separate test installation and keep the original
package and profile for recovery. For iOS, sign the app and tunnel extension
with your own provisioning profiles and Network Extension entitlement in
Xcode. The build script produces an unsigned build. Launch on a permitted
device, grant VPN access, and test the modified channel. Disconnect the
test VPN before returning to the original installation. Neither mobile
command signs with the distributor's private key by default.

## Before distributing a binary

Braid uses the source-based route in [LGPLv3 §4(d)(0)](https://spdx.org/licenses/LGPL-3.0-only.html)
and [GPLv3 §6(d)](https://spdx.org/licenses/GPL-3.0-only.html) for network
distribution. Check each target and distribution method separately.

- Provide the modified library's Minimal Corresponding Source under LGPLv3
  and the Corresponding Application Code in a form recipients can modify
  and relink. Include required inputs, scripts, flags, toolchain versions,
  change notices and dates. Supply any installation information required
  by LGPLv3 §4(e) and GPLv3 §6 for the specific delivery.
- Offer the matching materials at no extra charge alongside the binary.
  If hosted separately, place clear links next to the download and keep
  them available. Check all necessary external sources and terms, including
  [MPL-covered files](https://www.mozilla.org/en-US/MPL/2.0/FAQ/), generated
  code and native components. Maintain a reviewed mirror where needed.
- Provide prominent notices of EasyTier use and LGPL coverage and include
  both license texts. If your application displays copyright notices,
  include the library copyright and point to those texts there too.
  Preserve the right to modify and debug the library in your terms.

In a clean release checkout, the [desktop packager](SIZE.md) generates the
matching source archive and includes its digest in `SHA256SUMS`. To prepare
a separate source archive and test host relinking, use an output directory
outside the checkout.

```sh
cargo fetch --locked
python3 -B bundle/relink.py --output ../source-check --verify
```

Omit `--verify` to produce just the source archive. Verification modifies an
EasyTier version marker in an isolated copy and checks for it in the rebuilt
host executable offline in the development profile. It does not run that
executable. Also rebuild and
run the modified version on each target you ship. Record the command, target,
revision, checksums, tested result and any missing coverage.

To stage a separate Cargo source mirror in a disposable extracted tree,
first fetch the locked dependencies, then run

```sh
cargo vendor --locked --offline --versioned-dirs cargo-sources > cargo-source-config.toml
```

Review the generated [Cargo source configuration](https://doc.rust-lang.org/cargo/commands/cargo-vendor.html)
and the `cargo-sources/` contents. Merge the configuration into
`.cargo/config.toml` in the test tree, keep the mirror at the corresponding
relative path, and test an offline build with an empty Cargo home. Do not
upload a raw cache or unreviewed vendor directory. Dependencies may include
test fixtures, prebuilt binaries or separately licensed assets. Review the
mirror's redistribution terms, preserve its notices, and publish checksums
and instructions for any required mirror. Never replace Braid's existing
`vendor/` directory with Cargo's output.
