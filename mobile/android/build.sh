#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
sdk=${ANDROID_HOME:?}
tools=$sdk/build-tools/35.0.0
jar=$sdk/platforms/android-35/android.jar
abi=${2:-arm64-v8a}
case "$abi" in
  x86_64) target=x86_64-linux-android ;;
  arm64-v8a) target=aarch64-linux-android ;;
  *) exit 2 ;;
esac
out=$(mktemp -d)
mkdir -p "$out"/{classes,lib/$abi}
cp "$1" "$out/lib/$abi/libbraid_mobile.so"
cp -R assets "$out/assets"
python3 -B notices.py "$out/assets" "$target" "$out/lib/$abi/libbraid_mobile.so"
"$tools/aapt2" link -I "$jar" --manifest AndroidManifest.xml -A "$out/assets" -o "$out/raw.apk"
qr=${XDG_CACHE_HOME:-$HOME/.cache}/braid/core-3.5.3.jar
if [[ ! -f "$qr" ]]; then
  mkdir -p "$(dirname "$qr")"
  curl --retry 2 --max-time 45 -fsSL https://repo.maven.apache.org/maven2/com/google/zxing/core/3.5.3/core-3.5.3.jar -o "$out/core.jar"
  printf '%s  %s\n' 8d8064c1636fdaef7189dd9055c7d59950a8940a12f2293956446ec3c109fd82 "$out/core.jar" | sha256sum -c --status
  mv "$out/core.jar" "$qr"
fi
printf '%s  %s\n' 8d8064c1636fdaef7189dd9055c7d59950a8940a12f2293956446ec3c109fd82 "$qr" | sha256sum -c --status
javac -encoding UTF-8 --release 11 -cp "$jar:$qr" -d "$out/classes" src/*.java
"$tools/d8" --min-api 26 --lib "$jar" --output "$out" "$out"/classes/org/braidmesh/app/*.class "$qr"
(cd "$out";zip -q raw.apk classes.dex lib/$abi/libbraid_mobile.so)
"$tools/zipalign" -P 16 -f 4 "$out/raw.apk" "$out/ready.apk"
# Keep local previews distinct from release signing. Never store signing keys in the repo.
if [[ -n "${BRAID_ANDROID_KEYSTORE:-}" ]]; then
  : "${BRAID_ANDROID_KEY_ALIAS:?}" "${BRAID_ANDROID_STORE_PASS:?}" "${BRAID_ANDROID_KEY_PASS:?}"
  rev=$(python3 -B ../../bundle/release.py revision)
  grep -Fq "Braid-source-$rev.tar.gz" "$out/assets/SOURCE.md" || {
    echo "Use a clean, matching revision for release signing." >&2
    exit 1
  }
  python3 -B ../../bundle/relink.py --output "$out" >/dev/null
  apk="$out/Braid-signed.apk"
  "$tools/apksigner" sign --ks "$BRAID_ANDROID_KEYSTORE" --ks-key-alias "$BRAID_ANDROID_KEY_ALIAS" \
    --ks-pass env:BRAID_ANDROID_STORE_PASS --key-pass env:BRAID_ANDROID_KEY_PASS \
    --out "$apk" "$out/ready.apk"
else
  apk="$out/Braid-preview.apk"
  "$tools/apksigner" sign --ks "$HOME/.android/debug.keystore" --ks-pass pass:android --out "$apk" "$out/ready.apk"
fi
"$tools/apksigner" verify "$apk"
"$tools/zipalign" -c -P 16 4 "$apk"
if [[ -n "${BRAID_ANDROID_KEYSTORE:-}" ]]; then
  (cd "$out" && sha256sum Braid-signed.apk "Braid-source-$rev.tar.gz" >SHA256SUMS)
fi
echo "$apk"
