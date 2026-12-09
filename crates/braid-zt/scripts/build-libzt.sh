#!/bin/sh
# Stage the pinned native library next to the debug sidecar, without a system install.
set -eu
cd "$(dirname "$0")/.."
root=$PWD
src="$root/target/libzt-src"
build="$root/target/libzt-build"
rev=a707ea6ae0910efdc1125d04758c411e2e9ea4f9
mkdir -p target/debug target/libzt-tmp
export TMPDIR="$root/target/libzt-tmp"
case "$(uname -s)" in
    Darwin) artifact=libzt.dylib; set -- "-DCMAKE_OSX_ARCHITECTURES=$(uname -m)" ;;
    Linux) artifact=libzt.so; set -- ;;
    *) echo "native staging is only supported on Unix" >&2; exit 1 ;;
esac
if [ ! -d "$src/.git" ]; then
    git clone --no-checkout https://github.com/zerotier/libzt.git "$src"
fi
git -C "$src" checkout --detach "$rev"
git -C "$src" submodule update --init --depth 1
# GCC 14 rejects the vendored prometheus headers: std::invalid_argument without <stdexcept>.
prom="$src/ext/ZeroTierOne/ext/prometheus-cpp-lite-1.0/core/include/prometheus"
for header in "$prom/family.h" "$prom/registry.h"; do
    if [ -f "$header" ] && ! grep -q 'include <stdexcept>' "$header"; then
        tmp=$(mktemp)
        { printf '#include <stdexcept>\n'; cat "$header"; } > "$tmp"
        mv "$tmp" "$header"
    fi
done

cmake -S "$src" -B "$build" -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_POLICY_VERSION_MINIMUM=3.5 -DBUILD_HOST_SELFTEST=OFF "$@"
cmake --build "$build" --target zt-shared --parallel "${JOBS:-6}"
# Replace the link/file itself, never follow an existing symlink.
rm -f "target/debug/$artifact"
cp "$build/lib/$artifact" "target/debug/$artifact"
