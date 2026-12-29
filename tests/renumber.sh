#!/usr/bin/env bash
# A real TUN on each side. A working Braid path can mask a stale virtual IP.
set -euo pipefail
if [[ ${1-} != --isolated ]]; then
  : "${BIN:?set BIN to the local braid binary}"
  exec unshare -Urn -- bash "$0" --isolated "$(readlink /proc/self/ns/net)" "$(realpath "$BIN")"
fi
[[ $(readlink /proc/self/ns/net) != "$2" && $(ip -o link show | wc -l) == 1 ]]
[[ $(id -u) == 0 && -c /dev/net/tun ]]
bin=$3
umask 077
export LC_ALL=C
unset INVOCATION_ID XPC_SERVICE_NAME BRAID_RELAY_FILE
work=$(mktemp -d)
cd "$work"
export HOME="$work"
cleanup_renumber() {
  jobs -pr | xargs -r kill 2>/dev/null || true
  wait || true
  cd /
  rm -r -- "$work"
}
trap cleanup_renumber EXIT
ip link set lo up
unshare -n sleep 180 &
other=$!
for _ in $(seq 1 50); do
  [[ $(readlink /proc/self/ns/net) != "$(readlink "/proc/$other/ns/net")" ]] && break
  sleep .02
done
[[ $(readlink /proc/self/ns/net) != "$(readlink "/proc/$other/ns/net")" ]]
peer_net() { nsenter -t "$other" -n -- "$@"; }
ip link add lan1 type veth peer name lan2
ip link set lan2 netns "$other"
ip addr add 192.0.2.1/24 dev lan1
ip link set lan1 up
peer_net ip link set lo up
peer_net ip addr add 192.0.2.2/24 dev lan2
peer_net ip link set lan2 up

mkdir a b
key_a=$("$bin" keygen --out a/identity.key)
key_b=$("$bin" keygen --out b/identity.key)
write_profile() {
  local tmp
  tmp=$(mktemp "$1/config.XXXXXXXX")
  cat >"$tmp" <<EOF
node: $1
overlay: {ip: 172.29.73.$2, cidr: 172.29.73.0/24, hosts_sync: false}
update: {enabled: false}
drivers: {direct: {listen: '0.0.0.0:39511', stun_enabled: false}}
peers:
  $3:
    ip: 172.29.73.$4
    pubkey: '$5'
    static_direct: ['192.0.2.$4:39511']
EOF
  mv "$tmp" "$1/braid.yaml"
}
write_profile a 1 b 2 "$key_b"
write_profile b 2 a 1 "$key_a"
sha256sum a/identity.key b/identity.key >original.sha
start_node() {
  local prefix=()
  if [[ $1 == b ]]; then prefix=(nsenter -t "$other" -n --); fi
  "${prefix[@]}" "$bin" up --config "$work/$1/braid.yaml" --no-open \
    --admin-sock "$work/$1/sock" >"$1/log" 2>&1 &
  pid[$1]=$!
}
declare -A pid
restart_node() {
  kill -TERM "${pid[$1]}"
  wait "${pid[$1]}"
  start_node "$1"
}
check_path() {
  local deadline=$((SECONDS+30))
  until "$bin" ping b --count 3 --admin-sock "$work/a/sock" >probe 2>/dev/null &&
    awk '$2=="direct/192.0.2.2:39511" && $3=="3/3" {ok=1} END {exit !ok}' probe; do
    if ((SECONDS >= deadline)); then return 1; fi
    sleep .3
  done
}
check_tun() {
  ip route get "172.29.73.$1" | grep -Fq 'src 172.29.73.1 '
  peer_net ip route get 172.29.73.1 | grep -Fq "src 172.29.73.$1 "
  ping -n -W 2 -i .25 -c 3 "172.29.73.$1" | grep -q '3 received'
  peer_net ping -n -W 2 -i .25 -c 3 172.29.73.1 | grep -q '3 received'
}
edit_address() {
  local prefix=()
  if [[ $1 == POST ]]; then prefix=(nsenter -t "$other" -n --); fi
  "${prefix[@]}" python3 - "$@" <<'PY'
import json, sys, urllib.request as http
base = 'http://127.0.0.1:7735'
method, endpoint = sys.argv[1:]
req = http.Request(base+'/api/'+endpoint, json.dumps({'ip': '172.29.73.42'}).encode(),
                   headers={'Content-Type': 'application/json', 'Origin': base}, method=method)
assert json.load(http.build_opener(http.ProxyHandler({})).open(req, timeout=5))['restart_required']
PY
}
check_mapping() {
  python3 - "$bin" "$1" <<'PY'
import json, stat, subprocess, sys, urllib.request as http
from pathlib import Path
def status(node):
    return json.loads(subprocess.check_output([sys.argv[1], 'status', '--json',
                      '--admin-sock', str(Path(node, 'sock').absolute())]))
expected = '172.29.73.' + sys.argv[2]
assert status('b')['overlay_ip'] == '172.29.73.42'
assert status('a')['peers']['b']['ip'] == expected
profile = json.load(http.build_opener(http.ProxyHandler({})).open('http://127.0.0.1:7735/api/config', timeout=5))
assert next(p for p in profile['peers'] if p['name'] == 'b')['ip'] == expected
for node in ('a', 'b'):
    for name in ('braid.yaml', 'identity.key'):
        assert stat.S_IMODE(Path(node, name).stat().st_mode) == 0o600
PY
}

start_node a
start_node b
check_path
check_tun 2
echo 'renumber OK - original mapping and bidirectional TUN'
edit_address POST overlay
restart_node b
check_path
check_mapping 2
# Require an ordinary unanswered ping. An invocation or routing error is a failure.
if ping -n -W 1 -c 2 172.29.73.42 >partial 2>&1; then
  echo 'New IP unexpectedly reachable before updating A' >&2
  exit 1
else
  [[ $? == 1 ]]
fi
echo 'renumber OK - authenticated path still works, new IP unreachable with stale mapping'
edit_address PUT peers/b
restart_node a
check_path
check_mapping 42
check_tun 42
sha256sum --status -c original.sha
echo 'renumber OK - new mapping and bidirectional TUN, identities preserved'
