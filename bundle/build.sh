#!/usr/bin/env bash
set -euo pipefail

usage() {
    cat <<'EOF'
Usage: bundle/build.sh [--target TRIPLE] [--verify]

Build the single-process Braid desktop release on x86_64 GNU/Linux.
  --target TRIPLE  x86_64-unknown-linux-gnu (default) or x86_64-pc-windows-gnu
  --verify         Check the artifact and SHA-256 (always enabled).
  -h, --help       Show this help.

BRAID_CHANNELS selects minimal, vnt, easytier, rust-only, zerotier, compact,
tailscale, tailscale-rs, netbird, cloud or embedded (default). Windows
also needs the GNU Rust target and MinGW-w64 POSIX. CARGO_TARGET_DIR sets
the build directory. Output: dist/braid-<version>-<os>-amd64/ with one
executable and manifest.lock. No target executable is run during packaging.
Optional runtime libraries are separate. See docs/SINGLE_PROCESS.md.
EOF
}

fail() {
    printf 'bundle/build.sh: %s\n' "$*" >&2
    exit 1
}

target=''
while (( $# )); do
    case "$1" in
        --verify) ;;
        --target|--target=*)
            [[ -z "$target" ]] || fail 'specify --target only once'
            if [[ "$1" == --target ]]; then
                (( $# > 1 )) || fail '--target requires a Rust target triple'
                shift
                target=$1
            else
                target=${1#*=}
            fi
            [[ -n "$target" ]] || fail '--target requires a Rust target triple'
            ;;
        -h|--help) usage; exit 0 ;;
        *) fail "unknown option $1 (see --help)" ;;
    esac
    shift
done

repo=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cargo_target=${CARGO_TARGET_DIR:-"$repo/target/bundle"}
[[ "$cargo_target" == /* ]] || cargo_target="$PWD/$cargo_target"
export CARGO_TARGET_DIR="$cargo_target"
# Use size optimization only in the desktop packaging pipeline.
export CARGO_PROFILE_RELEASE_STRIP=${CARGO_PROFILE_RELEASE_STRIP:-symbols}
export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-3}
if [[ "${BRAID_TINY:-0}" == 1 ]]; then
    export CARGO_PROFILE_RELEASE_PANIC=abort
    export CARGO_PROFILE_RELEASE_OPT_LEVEL=z
    export CARGO_PROFILE_RELEASE_LTO=fat
    export CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1
    export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS="${CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS:+$CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS }-Cforce-unwind-tables=no -Clink-arg=-Wl,--icf=safe"
fi
export LC_ALL=C
cd "$repo"

host=$(rustc -vV | sed -n 's/^host: //p')
[[ "$host" == x86_64-unknown-linux-gnu ]] || fail "unsupported build host $host (requires x86_64 GNU/Linux)"
target=${target:-$host}
case "$target" in
    x86_64-unknown-linux-gnu)
        os=linux
        executable=braid
        objdump=objdump
        format=elf64-x86-64
        ;;
    x86_64-pc-windows-gnu)
        os=windows
        executable=braid.exe
        objdump=x86_64-w64-mingw32-objdump
        format=pei-x86-64
        export CC_x86_64_pc_windows_gnu=${CC_x86_64_pc_windows_gnu:-x86_64-w64-mingw32-gcc-posix}
        export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=${CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER:-"$CC_x86_64_pc_windows_gnu"}
        export AR_x86_64_pc_windows_gnu=${AR_x86_64_pc_windows_gnu:-x86_64-w64-mingw32-ar}
        for tool in "$CC_x86_64_pc_windows_gnu" "$CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER" \
            "$AR_x86_64_pc_windows_gnu" x86_64-w64-mingw32-dlltool x86_64-w64-mingw32-as; do
            command -v "$tool" >/dev/null || fail "missing MinGW-w64 tool: $tool"
        done
        [[ $("$CC_x86_64_pc_windows_gnu" -dumpmachine) == x86_64-w64-mingw32 ]] ||
            fail 'CC_x86_64_pc_windows_gnu must target Windows x64'
        ;;
    *) fail "unsupported desktop target $target (see --help)" ;;
esac
channels=${BRAID_CHANNELS:-embedded}
suffix="-$channels"
tools=(cargo python3 "$objdump")
case "$channels" in
    embedded) suffix=''; tools+=("${PROTOC:-protoc}") ;;
    tailscale|netbird|cloud|compact) ;;
    easytier|rust-only) tools+=("${PROTOC:-protoc}") ;;
    minimal|vnt|zerotier|tailscale-rs) ;;
    *) fail "unknown channel selection $channels" ;;
esac
for tool in "${tools[@]}"; do
    command -v "$tool" >/dev/null || fail "missing build tool: $tool"
done

if command -v sha256sum >/dev/null; then
    checksum=(sha256sum)
elif command -v shasum >/dev/null; then
    checksum=(shasum -a 256)
else
    fail 'install sha256sum or shasum to generate manifest.lock'
fi

dist="$repo/dist"
mkdir -p "$dist"
stage=$(mktemp -d "$dist/.braid-build.XXXXXX")
publish_lock=''
cleanup() {
    if [[ -n "$publish_lock" ]]; then
        if [[ -d "$stage/previous" && ! -e "$destination" ]]; then
            if ! mv "$stage/previous" "$destination"; then
                printf 'Previous bundle remains at %s\n' "$stage/previous" >&2
                rmdir "$publish_lock"
                return
            fi
        fi
        rmdir "$publish_lock"
    fi
    rm -rf -- "$stage"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# Resolve version.workspace via Cargo. Do not ask an EXE to report its version.
version=$(cargo metadata --locked --no-deps --format-version 1 | python3 -c '
import json, sys
cli, = [p for p in json.load(sys.stdin)["packages"] if p["name"] == "braid-cli"]
print(cli["version"])
')
[[ "$version" =~ ^[0-9][[:alnum:].+-]*$ ]] || fail "invalid braid-cli version: $version"

if [[ "$channels" == minimal || "$channels" == vnt || "$channels" == cloud || "$channels" == compact || "$channels" == netbird ]]; then
    export CARGO_PROFILE_RELEASE_OPT_LEVEL=${CARGO_PROFILE_RELEASE_OPT_LEVEL:-z}
    export CARGO_PROFILE_RELEASE_LTO=${CARGO_PROFILE_RELEASE_LTO:-fat}
    export CARGO_PROFILE_RELEASE_CODEGEN_UNITS=${CARGO_PROFILE_RELEASE_CODEGEN_UNITS:-1}
fi
if [[ "$os" == windows ]]; then
    export CARGO_PROFILE_RELEASE_OPT_LEVEL=${CARGO_PROFILE_RELEASE_OPT_LEVEL:-z}
else
    export CARGO_PROFILE_RELEASE_OPT_LEVEL=${CARGO_PROFILE_RELEASE_OPT_LEVEL:-s}
fi
revision=$(python3 -B bundle/release.py revision)
cargo_release=(python3 -B bundle/release.py cargo "$target")
build=(--release --locked -p braid-cli --features "$channels" --bin braid
       --target "$target" --target-dir "$cargo_target")
if [[ "${BRAID_TINY:-0}" == 1 ]]; then
    [[ "$os" == linux ]] || fail "BRAID_TINY requires Linux x86-64 and lld"
    build+=(--features small-logs)
    "${cargo_release[@]}" rustc "${build[@]}" -- -C link-arg=-Wl,-z,pack-relative-relocs \
        -C llvm-args=-enable-machine-outliner=always -C llvm-args=-enable-merge-functions \
        -C link-arg="-Wl,-T,$repo/bundle/linux-abort.ld" -C link-arg=-Wl,--no-eh-frame-hdr
elif [[ "$os" == linux && "${BRAID_PACK_RELR:-0}" == 1 ]]; then
    # Optional on modern GNU/Linux. Keep older glibc build environments supported.
    "${cargo_release[@]}" rustc "${build[@]}" -- -C link-arg=-Wl,-z,pack-relative-relocs
else
    "${cargo_release[@]}" build "${build[@]}"
fi

package="$stage/bundle"
artifact="$cargo_target/$target/release/$executable"
binary="$package/bin/$executable"
bash bundle/stage.sh "$artifact" "$package" "$os" "$revision"
header=$("$objdump" -f "$binary")
[[ "$header" == *"file format $format"* ]] || fail "expected a $format executable for $target"
hash=$("${checksum[@]}" < "$binary")
hash=${hash%% *}
[[ "$hash" =~ ^[0-9a-f]{64}$ ]] || fail 'invalid SHA-256 output'
size=$(stat -c '%s' "$binary")
[[ "$size" =~ ^[1-9][0-9]*$ ]] || fail 'empty executable'
printf '%s  %s\n' "$hash" "$artifact" | "${checksum[@]}" --check --status ||
    fail 'the staged executable differs from the Cargo artifact'

sed -e "s/__VERSION__/$version/g" -e "s/__OS__/$os/g" -e "s/__TARGET__/$target/g" \
    -e "s/__EXE__/$executable/g" -e "s/__SIZE__/$size/g" -e "s/__SHA256__/$hash/g" \
    bundle/manifest.yaml > "$package/manifest.lock"

echo "channel_profile: $channels" >> "$package/manifest.lock"
python3 -B bundle/release.py stage "$package" "$target" "$channels" build "$revision"
python3 -B bundle/release.py check "$package" "$os"
destination="$dist/braid-$version-$os-amd64$suffix"
mkdir "$destination.lock" || fail "could not lock bundle output at $destination"
publish_lock="$destination.lock"
if [[ -e "$destination" || -L "$destination" ]]; then
    [[ -d "$destination" && ! -L "$destination" ]] || fail "invalid bundle output at $destination"
    mv "$destination" "$stage/previous"
fi
mv "$package" "$destination"
printf 'Checked %s and SHA-256. Bundle assembled at %s\n' "$format" "$destination"
