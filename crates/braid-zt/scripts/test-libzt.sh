#!/usr/bin/env bash
# Linux-only offline restart test. Build the pinned SDK with build-libzt.sh first.
# SLOW_BIND=1 delays successful binds to exercise stop during native startup.
set -euo pipefail
umask 077
ulimit -c 0
root=$(cd "$(dirname "$0")/.." && pwd)
target=${CARGO_TARGET_DIR:-"$root/target"}
library=${1:-"$target/debug/libzt.so"}
[[ $(uname -s) == Linux && -f $library ]] || {
    echo "Requires Linux and a locally built patched libzt.so" >&2
    exit 1
}
target=$(cd "$target" && pwd)
work=$(mktemp -d "$target/zt-check.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
mkdir "$work"/{bin,home,tmp}

cargo test --manifest-path "$root/Cargo.toml" --offline --locked --lib \
    --no-default-features --features libzt --no-run --message-format=json > "$work/artifacts.json"
testbin=$(python3 -c '
import json, sys
print(next(v["executable"] for v in map(json.loads, sys.stdin)
           if v.get("executable") and v["target"]["name"] == "braid_zt"))
' < "$work/artifacts.json")
cp "$testbin" "$work/bin/zt-check"
cp "$library" "$work/bin/libzt.so"
env -i SLOW_BIND="${SLOW_BIND:-0}" PATH="$PATH" HOME="$work/home" TMPDIR="$work/tmp" ZEROTIER_HOME="$work/home" \
    OUTSIDE_net="$(readlink /proc/self/ns/net)" OUTSIDE_user="$(readlink /proc/self/ns/user)" \
    unshare -Urn -- sh -ec '
        ip link set dev lo up
        cd "$HOME"
        if [ "$SLOW_BIND" = 1 ]; then
            set -- -e inject=bind:delay_exit=80ms "$@"
        fi
        exec timeout --kill-after=2 600 strace -f -qq -s 0 -o "$TMPDIR/syscalls" \
            -e trace=execve,execveat,clone,clone3,fork,vfork,bind,connect,sendto,sendmsg,sendmmsg "$@"
    ' run "$work/bin/zt-check" --ignored --nocapture --test-threads 1 joined_native_restarts | tee "$work/result"
grep -q 'test result: ok. 1 passed' "$work/result"
if [[ ${SLOW_BIND:-0} == 1 ]]; then
    # An early return in stock run() leaked ~2.5 MiB per delayed bind.
    # Account for allocator warmup and allow 8 MiB of subsequent variation.
    awk '
        /^round 20 / { initial=$(NF-1) }
        /^round 100 / { final=$(NF-1) }
        END {
            printf "post-warmup RSS change %d KiB\n", final-initial
            exit (!initial || !final || final-initial > 8192)
        }' "$work/result"
fi
awk '
    /execve(at)?\(/ { execs++ }
    /(fork|vfork)\(/ || (/clone3?\(/ && !/CLONE_THREAD/) { processes++ }
    /bind\(/ && /AF_INET/ { binds++ }
    /(connect|sendto|sendmsg|sendmmsg)\(/ && (/AF_INET/ || !/AF_[A-Z]+/) { calls++ }
    END {
        printf "execs=%d child-processes=%d IP-binds=%d IP-connect/send-or-unresolved=%d\n", execs, processes, binds, calls
        exit (execs != 1 || processes || calls)
    }' "$work/tmp/syscalls"
