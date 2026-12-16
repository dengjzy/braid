# Third-party notices

See Cargo.lock for exact dependencies. The Rust NetBird channel uses tonic, prost, tokio-tungstenite boringtun-easytier 0.6.1 and is 0.12.1 (MIT OR Apache-2.0, https://github.com/algesten/str0m). The reference test server is separate.

| Component | Version or revision | License evidence |
| --- | --- | --- |
| [EasyTier](crates/braid-et/Cargo.toml) | 2.6.4 · `8428a89` | LGPLv3 in `easytier/LICENSE` (links to root `LICENSE`) |
| [VNT](crates/braid-vnt/Cargo.toml) and `packet` | 1.2.16 and 0.1.0 · `a82933a` | Apache-2.0 in `LICENSE` and `vnt/LICENSE`. Both Cargo license fields are absent. |
## Embedded WebUI and external libraries

The [WebUI](webui/pnpm-lock.yaml) includes `@ui-sdk/core` and `@ui-sdk/react`
0.1.0-beta.24 ([Apache-2.0](webui/licenses/ui-sdk.txt)), React and React DOM
19.1.0 and Scheduler 0.26.0 ([MIT](webui/licenses/react.txt)). [Vite](webui/vite.config.ts)
rewrites React DOM's error formatter for the [embedded page](crates/braid-core/src/webui.rs).

The Rust ZeroTier adapter uses a 570-byte public planet bootstrap snapshot from ZeroTier One 1.16.2. Protocol reference: https://github.com/zerotier/ZeroTierOne. It uses RustCrypto and lz4_flex. Review bootstrap redistribution before publication. Windows system TUN needs wintun.dll.
[tun-rs](crates/braid-core/Cargo.toml) 2.8.20 builds without `wintun-embed`.

## Redistribution review

Check copyrights, license texts, conditions, disclaimers, BSD non-endorsement
terms, change notices and applicable `NOTICE` files.

Profiles including EasyTier link it statically. LGPLv3 §4 covers prominent
use notices, GPLv3 and LGPLv3 texts, modification and reverse engineering for
debugging, and applicable installation information. For §4(d)(0), verify that
the Minimal Corresponding Source and Corresponding Application Code let a
recipient relink `braid` with a modified library. Test with matching sources
or relinkable objects, patches, lockfiles, rebuild inputs, WebUI
assets, toolchains, flags and scripts. Review static WinDivert inputs on Windows.

## Optional cloud profile

The cloud and tailscale-rs builds use tailscale-rs 0.7.1 under BSD-3-Clause.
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

The offline WebUI includes jsQR 1.4.0 (Apache-2.0). See webui/licenses/jsqr.txt in source or web-licenses/jsqr.txt in the desktop bundle.

## 0.1.0 desktop archives

Windows includes the unmodified amd64 Wintun 0.14.1 DLL from https://www.wintun.net/builds/wintun-0.14.1.zip under the prebuilt binary terms in Wintun-LICENSE.txt. Other platforms do not include this driver.

See https://github.com/dengjzy/braid/tree/v0.1.0 for corresponding source, vendored changes, Cargo.lock and build instructions. The desktop archives include the EasyTier and VNT license texts. Replace vendor/easytier with a compatible modified copy and rebuild using the embedded feature to relink.
