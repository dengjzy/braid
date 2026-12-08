#!/usr/bin/env bash
set -euo pipefail

usage() {
    cat <<'EOF'
Usage: bundle/build.sh [--verify] [--with-rust-sidecars]

Build a native Linux or macOS bundle under dist/ and verify its binaries.
  --verify              Run binary verification (enabled by default).
  --with-rust-sidecars  Include available Phase 0 Rust sidecar builds.
EOF
}

fail() {
    printf 'bundle/build.sh: %s\n' "$*" >&2
    exit 1
}

with_rust_sidecars=false
while (( $# )); do
    case "$1" in
        --verify) ;;
        --with-rust-sidecars) with_rust_sidecars=true ;;
        -h|--help) usage; exit 0 ;;
        *) fail "unknown option $1 (see --help)" ;;
    esac
    shift
done

repo=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$repo"

host=$(rustc -vV | sed -n 's/^host: //p')
case "$host" in
    *-apple-darwin) os=darwin ;;
    *-unknown-linux-*) os=linux ;;
    *) fail "unsupported native Rust host $host" ;;
esac
case "$host" in
    x86_64-*) arch=amd64 ;;
    aarch64-*) arch=arm64 ;;
    *) fail "unsupported native Rust architecture ${host%%-*}" ;;
esac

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

package="$stage/bundle"
bin="$package/bin"
mkdir -p "$bin"

cargo_target="$repo/target/bundle"
cargo build --release -p braid-cli --locked --target "$host" --target-dir "$cargo_target"
install -m 755 "$cargo_target/$host/release/braid" "$bin/braid"

components=(braid braid-ts braid-nb)
for name in braid-ts braid-nb; do
    (
        cd "$repo/sidecars/$name"
        GOWORK=off GOOS="$os" GOARCH="$arch" go build -mod=readonly -o "$bin/$name" .
    )
done

if "$with_rust_sidecars"; then
    for name in braid-et braid-vnt braid-zt; do
        crate="$repo/crates/$name"
        if [[ ! -f "$crate/Cargo.toml" ]]; then
            continue
        fi
        cargo build --release --locked --manifest-path "$crate/Cargo.toml" \
            --target "$host" --target-dir "$cargo_target" --bin "$name"
        install -m 755 "$cargo_target/$host/release/$name" "$bin/$name"
        components+=("$name")
    done
fi

rust_version() {
    local name=$1 reported_name=${2:-$1} output
    output=$("$bin/$name" --version) || return
    [[ "$output" == "$reported_name "* ]] || fail "invalid version output from $name: $output"
    printf '%s\n' "${output#"$reported_name "}"
}

check_version() {
    [[ "$2" =~ ^[0-9][[:alnum:].+-]*$ ]] || fail "invalid version reported by $1: $2"
}

version=$(rust_version braid braid-cli)
check_version braid "$version"
manifest="$package/manifest.lock"
printf 'version: "%s"\nos: %s\narch: %s\ncomponents:\n' "$version" "$os" "$arch" > "$manifest"
for name in "${components[@]}"; do
    case "$name" in
        braid) component_version=$version ;;
        braid-ts|braid-nb)
            output=$("$bin/$name" --self-test)
            printf '%s\n' "$output"
            component_version=$(printf '%s\n' "$output" | sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p')
            ;;
        *)
            "$bin/$name" --self-test
            component_version=$(rust_version "$name")
            ;;
    esac
    check_version "$name" "$component_version"
    hash=$("${checksum[@]}" < "$bin/$name")
    printf '  %s:\n    version: "%s"\n    path: bin/%s\n    sha256: "%s"\n' \
        "$name" "$component_version" "$name" "${hash%% *}" >> "$manifest"
done

destination="$dist/braid-$version-$os-$arch"
mkdir "$destination.lock" || fail "could not lock bundle output at $destination"
publish_lock="$destination.lock"
if [[ -e "$destination" || -L "$destination" ]]; then
    [[ -d "$destination" && ! -L "$destination" ]] || fail "invalid bundle output at $destination"
    mv "$destination" "$stage/previous"
fi
mv "$package" "$destination"
printf 'Bundle assembled and verified at %s\n' "$destination"
