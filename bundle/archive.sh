#!/usr/bin/env bash
# Run after the Linux and Windows builds, passing each output directory.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
out=$(mktemp -d "$root/dist/archives.XXXXXXXX")
for dir in "$@"; do
  os=$(awk '/^os: /{print $2}' "$dir/manifest.lock")
  case $os in linux|windows) ;; *) exit 2;; esac
  profile=$(awk '/^channel_profile: /{print $2}' "$dir/manifest.lock")
  name="Braid-$os-x64"
  case "$profile" in
    embedded|'') ;;
    minimal|vnt|tailscale-rs|cloud|rust-only|easytier|netbird|tailscale|zerotier) name+="-$profile" ;;
    *) exit 2 ;;
  esac
  folder="$out/$name"
  mkdir "$folder"
  cp -a "$dir/." "$folder/"
  cp "$root"/{LICENSE,THIRD_PARTY_NOTICES.md,docs/CHANNEL_PROFILES.md} "$folder/"
  cd "$folder"
  7z a -bd -tzip -mx=9 -mfb=258 -mpass=5 "$out/$name.zip" . >/dev/null
  if [[ "$os" == linux ]]; then
    XZ_OPT="-6 -T2" tar -C "$out" -cJf "$out/$name.tar.xz" "$name"
  else
    7z a -bd -t7z -mx=7 -mmt=3 "$out/$name.7z" . >/dev/null
  fi
  cd "$root"
done
cd "$out"
for file in Braid-*.*; do sha256sum "$file"; done >SHA256SUMS
echo "$out"
