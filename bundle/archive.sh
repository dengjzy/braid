#!/usr/bin/env bash
# Run after the Linux and Windows builds, passing each output directory.
set -euo pipefail
export TZ=UTC
root=$(cd "$(dirname "$0")/.." && pwd)
mkdir -p "$root/dist"
out=$(mktemp -d "$root/dist/archives.XXXXXXXX")
for dir in "$@"; do
  dir=$(cd "$dir" && pwd)
  os=$(awk '/^os: /{print $2}' "$dir/manifest.lock")
  case $os in linux|windows) ;; *) exit 2;; esac
  profile=$(awk '/^channel_profile: /{print $2}' "$dir/manifest.lock")
  name="Braid-$os-x64"
  case "$profile" in
    embedded|'') ;;
    minimal|compact|vnt|tailscale-rs|cloud|rust-only|easytier|netbird|tailscale|zerotier) name+="-$profile" ;;
    *) exit 2 ;;
  esac
  folder="$out/$name"
  python3 -B "$root/bundle/release.py" check "$dir" "$os"
  mkdir "$folder"
  cp -a "$dir/." "$folder/"
  python3 -B "$root/bundle/release.py" check "$folder" "$os"
  if ! grep -q '^Local preview only' "$folder/SOURCE.md"; then
    rev=$(python3 -B "$root/bundle/release.py" revision)
    grep -Fq "Braid-source-$rev.tar.gz" "$folder/SOURCE.md" || {
      echo "Build and archive the same clean source revision." >&2
      exit 1
    }
    python3 -B "$root/bundle/relink.py" --output "$out" >/dev/null
  fi
  find "$folder" -exec touch -d @315532800 {} +
  cd "$folder"
  7z a -bd -tzip -mx=9 -mfb=258 -mpass=5 "$out/$name.zip" . >/dev/null
  if [[ "$os" == linux ]]; then
    XZ_OPT="-6 -T2" tar --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner -C "$out" -cJf "$out/$name.tar.xz" "$name"
  else
    7z a -bd -t7z -mx=7 -mmt=3 "$out/$name.7z" . >/dev/null
  fi
  cd - >/dev/null
done
cd "$out"
for file in Braid-*.*; do sha256sum "$file"; done >SHA256SUMS
echo "$out"
