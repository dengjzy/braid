#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
sdk=${ANDROID_HOME:?}
tools=$sdk/build-tools/35.0.0
jar=$sdk/platforms/android-35/android.jar
abi=${2:-arm64-v8a}
case "$abi" in x86_64|arm64-v8a) ;; *) exit 2;; esac
out=$(mktemp -d)
mkdir -p "$out"/{classes,lib/$abi}
cp "$1" "$out/lib/$abi/libbraid_mobile.so"
"$tools/aapt2" link -I "$jar" --manifest AndroidManifest.xml -A assets -o "$out/raw.apk"
qr=${XDG_CACHE_HOME:-$HOME/.cache}/braid/core-3.5.3.jar
if [[ ! -f "$qr" ]]; then
  mkdir -p "$(dirname "$qr")"
  curl --retry 2 --max-time 45 -fsSL https://repo.maven.apache.org/maven2/com/google/zxing/core/3.5.3/core-3.5.3.jar -o "$out/core.jar"
  mv "$out/core.jar" "$qr"
fi
printf '%s  %s\n' 8d8064c1636fdaef7189dd9055c7d59950a8940a12f2293956446ec3c109fd82 "$qr" | sha256sum -c --status
javac -encoding UTF-8 --release 11 -cp "$jar:$qr" -d "$out/classes" src/*.java
"$tools/d8" --min-api 26 --lib "$jar" --output "$out" "$out"/classes/org/braidmesh/app/*.class "$qr"
(cd "$out";zip -q raw.apk classes.dex lib/$abi/libbraid_mobile.so)
"$tools/zipalign" -f 4 "$out/raw.apk" "$out/ready.apk"
"$tools/apksigner" sign --ks "$HOME/.android/debug.keystore" --ks-pass pass:android --out "$out/Braid-preview.apk" "$out/ready.apk"
"$tools/apksigner" verify "$out/Braid-preview.apk"
echo "$out/Braid-preview.apk"
