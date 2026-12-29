# Supplemental runtime notices

Some locked crates declare a license but omit its text in the Cargo archive.
[sources.json](sources.json) records the package and version, original location,
path relative to `licenses/`, and SHA-256 of each exact text or excerpt. The
notice generator verifies these hashes locally. It uses supplements
only for matching crates.io packages. Review new versions separately.

- For GitHub sources, the revision is the commit in the published crate's
  `.cargo_vcs_info.json`. Exceptions are documented below. For `rust-i18n-support 3.1.5`, the
  recorded revision was unavailable. The original manifest, README and all
  six Rust source files matched the [3.1.5 workspace checkout](https://github.com/longbridge/rust-i18n/tree/5624dcb1dd62c9b1a8eae5e9a10b957fd5932ff1/crates/support).
  That checkout's root LICENSE also matched the copy in `rust-i18n 3.1.5`.
- A fragment on a crate archive URL identifies the original member and
  inclusive line numbers. For the precis, quoted-string-parser and WinAPI
  packages, the source declaration permits Apache-2.0. The declaration and
  full Apache-2.0 terms are both included. Five encoding-index crates include
  a CC0 dedication. The corresponding CC0 text is from SPDX v3.26.0.
- For `bounded-integer 0.5.8`, the [maintainer explicitly approved](https://github.com/Kestrer/bounded-integer/issues/33#issuecomment-6220437897)
  the later ISC text for this version. The index pins that exact file.
- For `cesu8 1.1.0` on Android, all seven files in the locked archive match the
  [upstream release commit](https://github.com/emk/cesu8-rs/tree/f18962a9de5189f21600b7ff2898845157df4447)
  byte for byte. Both Rust source headers offer Apache-2.0 or MIT. Include
  both headers and the [Apache-2.0 text](https://www.apache.org/licenses/LICENSE-2.0.txt)
  alongside the archive's `COPYRIGHT-RUST.txt`.
- For `encoding_index_tests 0.1.4`, the [upstream manifest and Rust source](https://github.com/lifthrasiir/rust-encoding/tree/46ced9556ee23d84f9ed76604f8bcaee5cf27918/src/index/tests)
  match the published crate byte for byte. Retain both the manifest's CC0
  terms and the source header with its referenced repository MIT license.
- The Braid workspace builds EasyTier without the standalone CLI service
  manager. Its dependency `encoding-utils 0.1.0` lacks a complete MIT
  notice. Review the material before enabling that feature or distributing
  a separate build that includes it.
- Preview mode lists missing materials under **MANUAL REVIEW**. CI and
  packaging require the strict check to pass with no unresolved entries.

The check covers Cargo's normal dependency graph for one target and feature
selection. Review any additional attribution, source distribution, relinking,
driver and bundled-asset obligations for the actual release.
