# ZeroTier bootstrap data

[`src/planet.bin`](src/planet.bin) contains the 570 bytes of
`ZT_DEFAULT_WORLD` from [ZeroTier One 1.16.2, node/Topology.cpp](https://github.com/zerotier/ZeroTierOne/blob/1.16.2/node/Topology.cpp#L17-L35).
The only conversion is from the C++ hexadecimal initializer to raw bytes.
Copyright © ZeroTier, Inc. The data is covered by
[MPL-2.0](../../licenses/MPL-2.0.txt), as indicated in the file header and
[upstream license guide](https://github.com/zerotier/ZeroTierOne/blob/1.16.2/LICENSE.txt).

The adapter reads the built-in world and tries its four IPv4 endpoints at
startup. Builds require no network access for this file. A running official
client can receive [updated world definitions](https://docs.zerotier.com/protocol/).
Its cached file can therefore differ. Use a reviewed upstream source release
when updating the embedded data. Retest real root reachability on the
authorized test network after each change.

## Offline verification

From the Braid repository root, pass an unmodified checkout of the upstream
tag to this check. Both the upstream source and the derived bytes are pinned.

```sh
python3 - /path/to/ZeroTierOne-1.16.2 <<'PY'
import hashlib
import re
import sys
from pathlib import Path

source = (Path(sys.argv[1]) / "node/Topology.cpp").read_bytes()
if hashlib.sha256(source).hexdigest() != "2ecf0c5fe1cae0c48e1008b8abec3650e3b837a5a5c580b138e7d06646d7816b":
    raise SystemExit("Unexpected upstream source. Check the version and LF line endings.")
array = source.split(b"ZT_DEFAULT_WORLD[", 1)[1].split(b"{", 1)[1].split(b"}", 1)[0]
world = bytes(int(byte, 16) for byte in re.findall(rb"0x([0-9a-fA-F]{2})", array))
if world != Path("crates/braid-zt/src/planet.bin").read_bytes():
    raise SystemExit("Bootstrap data differs from upstream")
print(len(world), "bytes verified")
PY
cargo test --locked --offline --manifest-path crates/braid-zt/Cargo.toml --lib bootstrap_matches_the_pinned_upstream_world
```
