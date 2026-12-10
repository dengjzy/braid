# Third-party notices

Braid's own code is MIT (see [LICENSE](LICENSE)). It embeds one network engine per
channel, and those keep their own licenses. This file records what is bundled, under
what terms, and what that means for redistribution.

Everything below was read from the pinned source, not from memory.

## Bundled engines

| Channel | Component | Pinned version | License |
| --- | --- | --- | --- |
| `braid-ts` | [`tailscale.com`](https://github.com/tailscale/tailscale) (tsnet) | `v1.106.4` | BSD-3-Clause |
| `braid-nb` | [`netbirdio/netbird`](https://github.com/netbirdio/netbird) (`client/embed`) | `v0.85.0` | BSD-3-Clause |
| `braid-et` | [`EasyTier`](https://github.com/EasyTier/EasyTier) | git `8428a89` (2.6.4) | LGPL-3.0 |
| `braid-vnt` | [`vnt-dev/vnt`](https://github.com/vnt-dev/vnt) | git `a82933a` (1.2.17) | Apache-2.0 |
| `braid-zt` | [`zerotier/libzt`](https://github.com/zerotier/libzt) | git `a707ea6` | BSL-1.1 |

`braid` itself, the Direct channel and `braid-proto` are original work.

## What each one requires

### BSD-3-Clause — Tailscale, NetBird

Keep the copyright notice, the conditions and the disclaimer with any redistribution.
Do not use the project names to endorse your product. No other obligation.

NetBird's `management/`, `signal/`, `relay/` and `combined/` directories are AGPL-3.0
instead. `braid-nb` does not link them:

```sh
cd sidecars/braid-nb && GOWORK=off go list -deps . | grep -E 'netbirdio/netbird/(management|signal|relay|combined)'
# no output
```

Re-run that after any NetBird upgrade. If it ever prints a path, the AGPL terms apply to
the whole combined binary.

### Apache-2.0 — VNT

Keep the license, any `NOTICE` file and a statement of changes. Includes an express
patent grant. Compatible with distributing Braid under MIT.

### LGPL-3.0 — EasyTier

The one that constrains binary distribution. LGPL §4 permits combining it with an MIT
work, but the recipient must be able to relink against a modified EasyTier. Because the
Rust crate is statically linked into `braid-et`, publishing that binary requires shipping
one of:

- the object files / `.rlib` for `braid-et` plus a build script, or
- building `braid-et` as a shared library that loads EasyTier, or
- distributing `braid-et` as source that the user builds.

Shipping the license text and stating that EasyTier is used unmodified is necessary but
not sufficient on its own.

### BSL-1.1 — ZeroTier libzt

Source-available, not OSI-open, and it converts to a permissive license on its change
date. Its Additional Use Grant forbids three things; the relevant one:

> (2) Link or directly include the Licensed Work in a commercial or for-profit application
> or other product **not distributed under an Open Source Initiative (OSI) compliant
> license**.

Braid is distributed under MIT, which is OSI-compliant, so this condition is satisfied.
The other prohibitions still apply: no selling hosted ZeroTier services, no rebranding of
the licensed work, and the government-use restriction.

libzt is not statically linked: `braid-zt` `dlopen`s `libzt.dylib` / `libzt.so` beside
itself, so it ships as a separate file.

## Transitive dependencies

Both toolchains bring hundreds of crates and Go modules, each with its own license. To
enumerate them for a release:

```sh
cargo metadata --format-version 1 --all-features \
  | jq -r '.packages[] | "\(.name) \(.version) \(.license // "UNKNOWN")"' | sort -u

# per Go module
for d in sidecars/braid-ts sidecars/braid-nb; do
  (cd "$d" && GOWORK=off go list -m -f '{{.Path}} {{.Version}}' all)
done | sort -u
```

Anything reported as `UNKNOWN` needs a manual look before a public binary release.

## Scope

Using Braid privately imposes nothing: no distribution means no notice obligations. These
terms matter when you hand someone a binary or a bundle from `bundle/build.sh`.

## Embedded WebUI

| Component | Pinned version | License |
| --- | --- | --- |
| `@ui-sdk/react`, `@ui-sdk/core` | `0.1.0-beta.24` | [Apache-2.0](webui/licenses/ui-sdk.txt) |
| React, React DOM | `19.1.0` | [MIT](webui/licenses/react.txt) |

The WebUI bundles these libraries into the HTML embedded in `braid`. The
upstream library sources are used unmodified. Include the linked license texts
with binary redistributions.
