# Braid licensing and redistribution

Braid's own code in this revision is available under the [MIT license](LICENSE).
Keep its copyright and permission notice with copies or substantial portions.
Earlier grants for previously distributed versions are unaffected. This choice
covers Braid's original implementation. Dependencies, data and bundled binaries
retain their own terms.

**The six-channel Braid build uses EasyTier under the GNU Lesser General
Public License, version 3.** You may modify its LGPL portions, relink Braid
and reverse engineer the combined work to debug those modifications. See
[LGPLv3](licenses/LGPL-3.0.txt) and [GPLv3](licenses/GPL-3.0.txt).
Obtain the matching source with the binary. See `SOURCE.md` for the revision
and [docs/RELINKING.md](docs/RELINKING.md) in the source tree for instructions.
The desktop and Android packages include local copies named `RELINKING.md`
and `EasyTier-CHANGES.md`.

## What is included

Consult Cargo.lock and the target's CARGO-DEPENDENCIES.tsv for the versions
selected by a desktop build. Use the matching revision recorded in SOURCE.md.
Distribute the generated THIRD-PARTY-LICENSES.txt with the package. CI and
the desktop and Android packaging tools require a complete runtime inventory.
See [supplemental notices](licenses/upstream/README.md) for evidence and
[publication checks](docs/PUBLICATION.md) for the review process. Verify
generated code, the UI, fonts, and native libraries separately.

| Material | Origin and terms |
| --- | --- |
| EasyTier and its RPC build crate | [EasyTier 2.6.4](https://github.com/EasyTier/EasyTier/tree/8428a89d2dabc94c97d370ec607c6ca142473626), LGPLv3. Braid contributors modified the vendored library. See the [change notice dated 2026-12-30](vendor/easytier/BRAID-CHANGES.md) in the source tree. |
| VNT and packet | [VNT at a82933a](https://github.com/vnt-dev/vnt/tree/a82933a), Apache-2.0. The vendored tree contains local integration changes. Keep upstream notices, license and change markings. |
| Kameo | [0.21.1 upstream revision](https://github.com/tqwewe/kameo/tree/9a35f4b9e73792d0e9057df6180d41df615d46dd), MIT or Apache-2.0. Braid includes a local actor lifecycle fix. Both license texts are in vendor/kameo. |
| netdev, nix | Local platform adaptations under MIT. See licenses/netdev-MIT.txt and licenses/nix-MIT.txt. |
| NetBird adapter | Braid code uses independent components including tonic, prost, tokio-tungstenite, boringtun-easytier and is. The external reference service is separate. |
| ZeroTier bootstrap | Copyright © ZeroTier, Inc. The 570-byte ZT_DEFAULT_WORLD from [ZeroTier One 1.16.2](https://github.com/zerotier/ZeroTierOne/blob/1.16.2/node/Topology.cpp#L17-L35) is encoded as raw bytes under MPL-2.0. See crates/braid-zt/PLANET.md for source and verification. |
| Windows TUN | When included, the unmodified amd64 Wintun 0.14.1 DLL from [the official archive](https://www.wintun.net/builds/wintun-0.14.1.zip) is accompanied by Wintun-LICENSE.txt. Obtain Npcap independently if required. |
| Embedded WebUI | See webui/licenses in source or web-licenses in a package for React, React DOM, Scheduler, jsQR, QR code components and UI SDK. webui/vite.config.ts modifies React DOM error formatting. |
| Android | ZXing Core 3.5.3 is distributed with its Apache-2.0 text in assets/zxing-license.txt. |
| Optional Rune demo | Built separately. Inspect the pinned Rune revision and the font licenses in the demo notices before distribution. |

## Distribution steps by build

The default `embedded` desktop profile includes Direct, Tailscale, NetBird,
ZeroTier, EasyTier and VNT. The mobile library also selects `embedded`.
The `rust-only` and `easytier` profiles include EasyTier. The root workspace
builds EasyTier without its CLI service manager, TUN and fake TCP features.
These Braid builds exclude WinDivert, including on Windows. Reassess the
dependencies if enabling those features or building a standalone workspace.
The `cloud` profile omits EasyTier and VNT. Source archives containing
`vendor/` retain upstream terms regardless of the binary profile.

* For MPL-2.0 components provide the covered files, including changes, under
  MPL-2.0 and tell recipients where to obtain that source. Keep the matching
  upstream revisions available. See licenses/MPL-2.0.txt.
* Braid statically links EasyTier. Supply both GNU license texts and the
  notices with every such binary. Under LGPLv3 section 4(d)(0), provide
  the Minimal Corresponding Source and Corresponding Application Code
  on terms allowing recombination and relinking. Include any required
  installation information. For downloads, follow GPLv3 section 6(d).
* Publish `Braid-source-<full-commit>.tar.gz` and clear access instructions
  for any necessary external sources alongside the binary at no extra
  charge. The archive covers tracked inputs. Registry and Git dependency
  sources are separate. Maintain their availability. Provide toolchain
  versions and build flags. Verify that recipients can rebuild, install
  and run with a compatible modified library on each target.
* Retain copyright, attribution, disclaimer, modification and applicable
  NOTICE files. The Apache license text is in licenses/Apache-2.0.txt.

## Tailscale components

Braid uses components of tailscale-rs 0.7.1, including in some Direct builds.

BSD 3-Clause License

Copyright (c) 2026 Tailscale Inc & contributors.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this
   list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright notice,
   this list of conditions and the following disclaimer in the documentation
   and/or other materials provided with the distribution.

3. Neither the name of the copyright holder nor the names of its
   contributors may be used to endorse or promote products derived from
   this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE
FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
