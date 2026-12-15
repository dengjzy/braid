#!/usr/bin/env bash
set -euo pipefail

usage() {
    cat <<'EOF'
Usage: bundle/build.sh [--target TRIPLE] [--verify]

Build the single-process Braid desktop release on x86_64 GNU/Linux.
  --target TRIPLE  x86_64-unknown-linux-gnu (default) or x86_64-pc-windows-gnu
  --verify         Check the artifact and SHA-256 (always enabled).
  -h, --help       Show this help.

Uses Cargo, Go with cgo, GNU patch, protoc, Python 3 and binutils. Windows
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
export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-3}
export GOMAXPROCS=${GOMAXPROCS:-4}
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
        # braid-go's build.rs uses this target-specific CC for its one Go
        # c-archive. Leave CC/GOOS for host-side build scripts untouched.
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
for tool in cargo go patch "${PROTOC:-protoc}" python3 "$objdump"; do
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

cargo build --release --locked -p braid-cli --features embedded --bin braid \
    --target "$target" --target-dir "$cargo_target"

package="$stage/bundle"
artifact="$cargo_target/$target/release/$executable"
binary="$package/bin/$executable"
mkdir -p "$package/bin"
install -m 755 "$artifact" "$binary"
header=$("$objdump" -f "$binary")
[[ "$header" == *"file format $format"* ]] || fail "expected a $format executable for $target"
hash=$("${checksum[@]}" < "$binary")
hash=${hash%% *}
[[ "$hash" =~ ^[0-9a-f]{64}$ ]] || fail 'invalid SHA-256 output'
size=$(stat -c '%s' "$binary")
[[ "$size" =~ ^[1-9][0-9]*$ ]] || fail 'empty executable'
printf '%s  %s\n' "$hash" "$artifact" | "${checksum[@]}" --check --status ||
    fail 'the staged binary differs from the Cargo artifact'

sed -e "s/__VERSION__/$version/g" -e "s/__OS__/$os/g" -e "s/__TARGET__/$target/g" \
    -e "s/__EXE__/$executable/g" -e "s/__SIZE__/$size/g" -e "s/__SHA256__/$hash/g" \
    bundle/manifest.yaml > "$package/manifest.lock"

destination="$dist/braid-$version-$os-amd64"
mkdir "$destination.lock" || fail "could not lock bundle output at $destination"
publish_lock="$destination.lock"
if [[ -e "$destination" || -L "$destination" ]]; then
    [[ -d "$destination" && ! -L "$destination" ]] || fail "invalid bundle output at $destination"
    mv "$destination" "$stage/previous"
fi
mv "$package" "$destination"
printf 'Checked %s and SHA-256. Bundle assembled at %s\n' "$format" "$destination"
