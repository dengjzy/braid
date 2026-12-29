#!/usr/bin/env bash
# Keep the original ELF and manifest available for diagnostics.
set -euo pipefail
src=${1:?Pass the embedded Linux bundle directory}
packer=${UPX:-upx}
unset UPX
dst="${src%/}-upx"
[[ -f "$src/bin/braid" && ! -e "$dst" && ! -L "$dst" ]]
grep -Fxq 'channel_profile: embedded' "$src/manifest.lock"
grep -Fxq 'target: linux-x86_64' "$src/manifest.lock"
root=$(cd "$(dirname "$0")/.." && pwd)
python3 -B "$root/bundle/release.py" check "$src" linux
stage=$(mktemp -d "${src%/}.pack.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
cp -a "$src" "$stage/full"
bin="$stage/full/bin/braid"
manifest="$stage/full/manifest.lock"
hash=$(sha256sum < "$bin" | cut -d' ' -f1)
grep -Fxq "    sha256: \"$hash\"" "$manifest"
"$packer" --best --lzma "$bin"
"$packer" -t "$bin"
"$packer" -d -o "$stage/restored" "$bin"
cmp "$src/bin/braid" "$stage/restored"
size=$(stat -c %s "$bin")
new=$(sha256sum < "$bin" | cut -d' ' -f1)
sed -i -e "s/^    size: .*/    size: $size/" -e "s/$hash/$new/" "$manifest"
grep -Fxq "    size: $size" "$manifest"
grep -Fxq "    sha256: \"$new\"" "$manifest"
mv -T "$stage/full" "$dst"
printf '%s %s bytes\n' "$dst/bin/braid" "$size"
