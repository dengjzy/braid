# Third-party notices

`cargo build -p braid-cli --features embedded` produces one desktop executable,
`braid`. It includes Direct, the [Rust engines and ZeroTier loader](crates/braid-native/Cargo.toml),
and [one Go archive](crates/braid-go/build.rs) (`libbraid_go.a`) with both SDKs
and one runtime. Standalone channel targets are development fixtures.
Braid's [LICENSE](LICENSE) contains the MIT text. [Cargo.toml](Cargo.toml)
declares `MIT OR Apache-2.0` for workspace packages.

## Selected build inputs

See [Cargo.lock](Cargo.lock) and the combined [go.mod](crates/braid-go/go/go.mod)
and [go.sum](crates/braid-go/go/go.sum) for exact sources and checksums.

| Component | Version or revision | License evidence |
| --- | --- | --- |
| [EasyTier](crates/braid-et/Cargo.toml) | 2.6.4 · `8428a89` | LGPLv3 in `easytier/LICENSE` (links to root `LICENSE`) |
| [VNT](crates/braid-vnt/Cargo.toml) and `packet` | 1.2.16 and 0.1.0 · `a82933a` | Apache-2.0 in `LICENSE` and `vnt/LICENSE`. Both Cargo license fields are absent. |
| `tailscale.com/tsnet` | v1.106.4 | BSD-3-Clause in module `LICENSE` · © 2020 Tailscale Inc & contributors |
| `github.com/netbirdio/netbird/client/embed` | v0.85.0 | BSD-3-Clause with exceptions in root `LICENSE` · © 2022–2026 NetBird GmbH & AUTHORS |
| Go runtime | go1.27.5 in checked archives | BSD-style `$GOROOT/LICENSE` · © 2009 The Go Authors |
| Windows `windivert` and `windivert-sys` | 0.6.0 and 0.10.0 · `adcc56d` | Manifests declare LGPL-3.0-or-later. Vendored C code has separate terms in `windivert-sys/vendor/LICENSE` (LGPLv3 or GPLv2). |

The build patches private SDK copies in `OUT_DIR/go` and selects them via
`replace`. [Tailscale changes](crates/braid-go/patches/tailscale.patch) isolate
credentials and environment settings and reject control-plane exit requests.
[NetBird changes](crates/braid-go/patches/netbird.patch) enforce userspace
networking, omit the SOCKS proxy and support login cancellation.
`github.com/cloudflare/circl` resolves to `codeberg.org/cunicu/circl`
`v0.0.0-20230801113412-fec58fc7b5f6`.

NetBird's root license names `management/`, `signal/`, `relay/` and `combined/`
as AGPLv3. `proxy/` and `tools/idp-migrate/` also contain AGPLv3 license files.
The Linux and Windows amd64 package checks found no imports under those six
paths. They did find distinct packages under `shared/`. Recheck each build.

## Embedded WebUI and external libraries

The [WebUI](webui/pnpm-lock.yaml) includes `@ui-sdk/core` and `@ui-sdk/react`
0.1.0-beta.24 ([Apache-2.0](webui/licenses/ui-sdk.txt)), React and React DOM
19.1.0 and Scheduler 0.26.0 ([MIT](webui/licenses/react.txt)). [Vite](webui/vite.config.ts)
rewrites React DOM's error formatter for the [embedded page](crates/braid-core/src/webui.rs).

**libzt and wintun.dll are not bundled.** Live ZeroTier [loads](crates/braid-zt/src/driver/native.rs)
`libzt.so` or `libzt.dll` beside the executable. The [staging helper](crates/braid-zt/scripts/build-libzt.sh)
pins `a707ea6` for source builds. Windows system TUN needs `wintun.dll`.
[tun-rs](crates/braid-core/Cargo.toml) 2.8.20 builds without `wintun-embed`.
Go's Wintun bindings are separate from the DLL. Review the actual runtime
binaries and their dependencies separately.

## Redistribution review

Check copyrights, license texts, conditions, disclaimers, BSD non-endorsement
terms, change notices and applicable `NOTICE` files.

The `braid` executable statically links EasyTier. LGPLv3 §4 covers prominent
use notices, GPLv3 and LGPLv3 texts, modification and reverse engineering for
debugging, and applicable installation information. For §4(d)(0), verify that
the Minimal Corresponding Source and Corresponding Application Code let a
recipient relink `braid` with a modified library. Test with matching sources
or relinkable objects, patches, lockfiles, Go archive or rebuild inputs, WebUI
assets, toolchains, flags and scripts. Review static WinDivert inputs on Windows.

## Recheck a build

From the repository root, use the build's toolchain and populated caches. Set
`OUT_DIR` to the `braid-go` build script's absolute `out_dir` from Cargo's
`--message-format=json` output. For Windows use `x86_64-pc-windows-gnu`,
`GOOS=windows` and the build's MinGW `CC`.

```sh
target=x86_64-unknown-linux-gnu
cargo tree --frozen -p braid-cli --features embedded --target "$target" -e normal,build -f '{p} {f}'
cargo metadata --frozen --format-version 1 --features braid-cli/embedded --filter-platform "$target" \
  | jq -r '.packages[] | [.name, .version, .source, (.license // .license_file // "CHECK")] | @tsv'
tags=$(sed -n 's/.*"-tags=\([^"]*\)".*/\1/p' crates/braid-go/build.rs)
test -n "$tags" && (
  cd "${OUT_DIR:?}/go" || exit 1
  GOWORK=off GOPROXY=off CGO_ENABLED=1 GOOS=linux GOARCH=amd64 \
    go list -deps -mod=readonly -buildmode=c-archive -buildvcs=false -trimpath -tags="$tags" \
      -f '{{.ImportPath}} {{with .Module}}{{.}}{{end}}' .
)
```

These commands show build inputs. Final artifact contents, complete transitive
notices and the relinking procedure remain unverified.
