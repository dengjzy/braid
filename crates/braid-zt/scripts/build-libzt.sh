#!/usr/bin/env bash
# Build a private libzt bundle from pinned sources. No system install.
# LIBZT_SOURCE_DIR can point to a read-only clone with all three submodules.
# scripts/build-libzt.sh [output-directory]
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
target=${CARGO_TARGET_DIR:-"$root/target"}
output=${1:-"$target/debug"}
rev=a707ea6ae0910efdc1125d04758c411e2e9ea4f9
case "$(uname -s)" in
    Darwin) artifact=libzt.dylib ;;
    Linux) artifact=libzt.so ;;
    *) echo "This build script supports Linux and macOS" >&2; exit 1 ;;
esac
mkdir -p "$target" "$output"
target=$(cd "$target" && pwd)
work=$(mktemp -d "$target/zt-build.XXXXXXXX")
staged=
trap 'rm -rf -- "$work"; if [[ -n $staged ]]; then rm -f -- "$staged"; fi' EXIT
export TMPDIR="$work/tmp"
mkdir "$TMPDIR"
src="$work/src"
build="$work/build"
repos=${LIBZT_SOURCE_DIR:-"$work/repos"}

# Export each pinned Git tree into a disposable copy. Do not patch shared
# checkouts or reuse an old, potentially differently patched build tree.
export_tree() {
    local name=$1 pin=$2 url=$3 repo="$repos/$1"
    if [[ -z ${LIBZT_SOURCE_DIR:-} ]]; then
        git init --quiet "$repo"
        GIT_TERMINAL_PROMPT=0 git -C "$repo" -c credential.helper= fetch \
            --no-tags --no-recurse-submodules --depth=1 "$url" "$pin"
    fi
    mkdir -p "$src/$name"
    git -C "$repo" archive "$pin" | tar -xf - -C "$src/$name"
}
export_tree . "$rev" https://github.com/zerotier/libzt.git
for sub in ext/ZeroTierOne ext/lwip ext/lwip-contrib; do
    pin=$(git -C "$repos" rev-parse "$rev:$sub")
    url=$(git config -f "$src/.gitmodules" --get "submodule.$sub.url")
    export_tree "$sub" "$pin" "$url"
done
patch -d "$src" --batch --fuzz=0 -p1 < "$root/scripts/joined-stop.patch"

# The vendored Prometheus code needs std::invalid_argument from <stdexcept>.
cmake -S "$src" -B "$build" -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_POLICY_VERSION_MINIMUM=3.5 -DCMAKE_CXX_FLAGS="-include stdexcept" \
    -DBUILD_SHARED_LIB=ON -DBUILD_STATIC_LIB=OFF -DALLOW_INSTALL_TARGET=OFF \
    -DBUILD_HOST_SELFTEST=OFF -DBUILD_HOST_EXAMPLES=OFF -DZTS_DISABLE_CENTRAL_API=ON
cmake --build "$build" --target zt-shared --parallel "${CARGO_BUILD_JOBS:-3}"
# Publish atomically so a running process keeps its original library mapping.
staged=$(mktemp "$output/.libzt.XXXXXXXX")
cp "$build/lib/$artifact" "$staged"
chmod 755 "$staged"
mv -f "$staged" "$output/$artifact"
staged=
echo "Built $output/$artifact from libzt $rev with joined shutdown"
