#!/usr/bin/env bash
# Two independent Linux LAN stacks. A node discards broadcasts from its own IP.
set -euo pipefail
if [[ ${1-} != --isolated ]]; then
  : "${BIN:?set BIN to the local braid binary}"
  exec unshare -Urn -- bash "$0" --isolated "$(readlink /proc/self/ns/net)" "$(realpath "$BIN")"
fi
[[ $(readlink /proc/self/ns/net) != "$2" && $(ip -o link show | wc -l) == 1 && $(id -u) == 0 ]]
bin=$3
umask 077
work=$(mktemp -d)
cd "$work"
cleanup_rediscovery() {
  jobs -pr | xargs -r kill 2>/dev/null || true
  wait || true
  cd /
  rm -r -- "$work"
}
trap cleanup_rediscovery EXIT
ip link set lo up
unshare -n sleep 150 &
other=$!
for _ in $(seq 1 50); do
  if [[ $(readlink /proc/self/ns/net) != "$(readlink "/proc/$other/ns/net")" ]]; then break; fi
  sleep .02
done
[[ $(readlink /proc/self/ns/net) != "$(readlink "/proc/$other/ns/net")" ]]
peer_net() { nsenter -t "$other" -n -- "$@"; }
ip link add lan1 type veth peer name lan2
ip link set lan2 netns "$other"
ip link set lan1 up
peer_net ip link set lo up
peer_net ip link set lan2 up
ip addr add 10.44.1.1/24 brd + dev lan1
peer_net ip addr add 10.44.1.2/24 brd + dev lan2

for i in 1 2; do
  "$bin" init --config "$i/c.yaml" --name "qa-$i" --cidr 172.29.73.0/24 --ip "172.29.73.$i" >/dev/null
  printf 'drivers:\n  direct: {listen: "0.0.0.0:3961%s", stun_enabled: false}\n' "$i" >>"$i/c.yaml"
done
for i in 1 2; do
  j=$((3-i))
  ticket=$("$bin" invite --config "$j/c.yaml" --endpoint "10.44.1.$j:3961$j")
  "$bin" join "$ticket" --config "$i/c.yaml" >/dev/null
  unset ticket
  prefix=()
  if [[ $i == 2 ]]; then prefix=(nsenter -t "$other" -n --); fi
  "${prefix[@]}" "$bin" up --config "$i/c.yaml" --no-tun --no-ui --admin-sock "$work/$i/sock" >"$i/log" 2>&1 &
done

# Require three replies on the new address in each direction. A live backup
# or an old address still present in the status table does not count.
check_lan() {
  local subnet=$1 i j endpoint
  for i in 1 2; do
    j=$((3-i))
    endpoint="direct/10.44.$subnet.$j:3961$j"
    local deadline=$((SECONDS+32))
    until "$bin" ping "qa-$j" --count 3 --admin-sock "$work/$i/sock" >probe 2>/dev/null &&
      awk -v link="$endpoint" '$2 == link && $3 == "3/3" {ok=1} END {exit !ok}' probe; do
      if ((SECONDS >= deadline)); then echo "No 3/3 replies via $endpoint" >&2; return 1; fi
      sleep .4
    done
    "$bin" status --json --admin-sock "$work/$i/sock" | python3 -c '
import json,sys
node = json.load(sys.stdin)
assert node["overlay_ip"] == "172.29.73." + sys.argv[1]
assert node["peers"]["qa-" + sys.argv[2]]["ip"] == "172.29.73." + sys.argv[2]
' "$i" "$j"
    echo "qa-$i to qa-$j via $endpoint OK, overlay addresses unchanged"
  done
}
check_lan 1
ip addr del 10.44.1.1/24 dev lan1
peer_net ip addr del 10.44.1.2/24 dev lan2
ip addr add 10.44.2.1/24 brd + dev lan1
peer_net ip addr add 10.44.2.2/24 brd + dev lan2
check_lan 2
