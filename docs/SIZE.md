# Braid desktop archive size

The default desktop bundle runs one Rust process. The launcher starts
`braid desktop` and the system browser displays the WebUI served on loopback.
Direct, Tailscale, NetBird, ZeroTier, EasyTier and VNT are all built in with
`--features embedded`. The CLI and service can run independently of the browser.
Rune is an optional client built separately.

## Budget

The [desktop packager](../bundle/desktop.py) compares each archive with its
platform baseline. The default limit is 110% of that size, rounded down to whole bytes.

| Platform | Archive | Baseline in bytes | Limit in bytes |
| --- | --- | ---: | ---: |
| Linux x64 | tar.xz | 10,655,212 | 11,720,733 |
| Windows x64 | ZIP | 19,381,094 | 21,319,203 |
| macOS arm64 | ZIP | 18,496,518 | 20,346,169 |

## Reproduce

Use the [build prerequisites](BUILD.md) and Python 3.11+ with lzma support.
Cargo dependencies must already be cached for the target. After changing
the WebUI, rebuild the checked-in page in `webui/` before packaging.
Run from the repository root.

```sh
# Prepare the locked inputs for the host and cross builds
cargo fetch --locked

# Linux x64 on Linux x64
python3 -B bundle/desktop.py

# Windows x64 from Linux x64 using MinGW-w64 POSIX
python3 -B bundle/desktop.py --target x86_64-pc-windows-gnu --wintun /path/to/wintun

# Apple Silicon on Apple Silicon with Xcode command line tools
python3 -B bundle/desktop.py --target aarch64-apple-darwin
```

For Windows, supply the extracted Wintun 0.14.1 directory containing
`bin/amd64/wintun.dll` and `LICENSE.txt`. The script checks both files against pinned SHA-256 values for the official
archive and includes them in the ZIP. Use a clean Git checkout for release
builds and confirm the source revision in SOURCE.md. The macOS
build uses an ad-hoc signature and does not perform notarization.

The build runs Cargo with `--release --locked --offline`, strips symbols
and optimizes for size (`s` on Unix, `z` on Windows). Linux uses an x86
branch filter and a single LZMA2 dictionary at preset 9. Allow about
700 MiB of memory for compression. ZIP uses Deflate level 9.

Each run creates a fresh `desktop-*` directory under `CARGO_TARGET_DIR`
(default `target/ub-pack`). It contains the staged folder, archive, third-party notices and
`SHA256SUMS`. A clean checkout also produces `Braid-source-<full-commit>.tar.gz`
and records its checksum. Publish the source with the matching binary.
The size limit applies to the desktop download alone. See the
[relinking guide](RELINKING.md) for external dependency sources and target
verification. Packages marked as local previews are for testing only.

The script checks that the executable embeds the current
`webui_page.html`, records the executable size and SHA-256 in
`manifest.lock`, and prints the archive size and budget. It exits nonzero
on a budget failure and keeps the output for diagnosis. Use
`--budget-percent 105` for a stricter check. The executable's uncompressed
size is reported separately. The packaging step never launches the node.

## Manual Apple Silicon check

The [macOS desktop size workflow](../.github/workflows/macos-desktop-size.yml)
uses a [GitHub-hosted arm64 runner](https://docs.github.com/en/actions/reference/runners/github-hosted-runners).
It runs only on manual dispatch. Make sure the workflow is on the default
branch and the selected revision includes the complete change set, including
the Rust modules, lockfile, embedded page, `bundle/desktop.py`,
`bundle/test_desktop.py`, `docs/MEMBERSHIP.md` and `docs/DIAGNOSTICS.md`.
The runner sees only files in the selected revision.

In GitHub Actions, select **macOS desktop size**, then **Run workflow**,
choose the branch and an Apple Silicon image (`macos-15` or `macos-26`) and
start the run. The job fetches the locked dependencies
before switching Cargo to offline mode. It builds the six-channel ZIP, checks
the 110% budget, verifies SHA-256 and tests ZIP integrity. Read the byte
count in the job summary or the packaging step log on failure. The job has
read-only repository access and creates no releases. The default run uploads
no artifacts. To match a build on another platform, supply the full commit
SHA in `source_commit`. It must belong to the selected branch's history.

To retrieve a preview without publishing the ZIP, optionally supply an
[age](https://github.com/FiloSottile/age) public recipient. Keep your key
outside the checkout. Only enter the `age1...` output of the second command
in the workflow's `recipient` field. The runner uploads only encrypted bytes
as a one-day Actions artifact. Anyone with access to the run can download
the ciphertext. After the run, use its numeric ID and compare the decrypted
ZIP's digest to the SHA-256 printed by the verification step.

```sh
age-keygen -o "$HOME/braid-preview.key"
age-keygen -y "$HOME/braid-preview.key"
gh run download "$RUN_ID" -n Braid-macos-arm64-encrypted -D "$HOME/braid-preview"
cd "$HOME/braid-preview"
age -d -i "$HOME/braid-preview.key" -o Braid-macos-arm64.zip Braid-macos-arm64.zip.age
shasum -a 256 Braid-macos-arm64.zip
```

Keep the source archive and notices with any distribution. The macOS
preview uses an ad-hoc code signature and has no Apple notarization.

To keep a ZIP locally, use a native Apple Silicon Mac with Xcode command
line tools, current stable Rust, `protoc` and Python 3 with lzma support.
From the repository root, run

```sh
cargo fetch --locked
python3 -B -m unittest bundle.test_desktop
CARGO_NET_OFFLINE=true python3 -B bundle/desktop.py --target aarch64-apple-darwin
```
