# Braid modifications to EasyTier

**Braid contributors modified this copy of EasyTier.** This notice describes
the source as of **2026-12-30**, including the conditional WinDivert dependency
change on that date. The snapshot date does not date every earlier change.

The upstream base is [EasyTier 2.6.4 at commit 8428a89](https://github.com/EasyTier/EasyTier/tree/8428a89d2dabc94c97d370ec607c6ca142473626).
This tree contains the library and its companion
[`easytier-rpc-build`](../easytier-rpc-build/) generator. The library and
Braid's changes to it remain under [LGPLv3](../LICENSE), incorporating the
[GPLv3](../../licenses/GPL-3.0.txt). Retain upstream authorship, notices and
the terms of separately licensed components.

## Integration changes

- The Braid workspace selects this source with its root Cargo patch. It
  builds the library with `wireguard` and `websocket` and supplies its own
  tunnel and service management. The standalone EasyTier CLI's service
  manager is optional and remains enabled by the default and full features.
- The Windows build no longer searches for bundled packet driver binaries.
  Braid's MinGW adapter generates a delay import library from
  `crates/braid-et/Packet.def`. The driver binaries are not in this tree.
- On Windows x86 and x64 the WinDivert dependency is optional. EasyTier's
  `tun` and `faketcp` features still select it. The Windows UDP broadcast
  relay follows the virtual NIC feature. The Braid root build enables
  neither feature and needs no WinDivert package.
- Keep the layout of the shared license, readmes, assets and generator
  when replacing the library. Source archives preserve their relative links.

See [rebuilding and relinking Braid](../../docs/RELINKING.md) for the
workspace build, replacement and test procedure.
