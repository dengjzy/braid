#!/usr/bin/env bash
# Linux only. Use two different local Braid builds of this revision. The
# candidate should have a higher BRAID_BUILD_RANK. No host routes or services.
# Set BRAID_TEST_FAIL_HEALTH=1 to disconnect B and exercise the 90s timeout.
set -euo pipefail

if [[ ${1-} != --isolated ]]; then
  [[ $# == 2 ]] || { echo "Usage: bash tests/update-tun.sh OLD NEW" >&2; exit 2; }
  exec unshare -Urn -- bash "$0" --isolated "$(readlink /proc/self/ns/net)" "$(realpath "$1")" "$(realpath "$2")"
fi
[[ $(readlink /proc/self/ns/net) != "$2" && $(ip -o link show | wc -l) == 1 ]]
[[ $(id -u) == 0 && -c /dev/net/tun ]]
old=$3
new=$4
! cmp -s "$old" "$new" || { echo "Builds must differ" >&2; exit 2; }
umask 077
unset INVOCATION_ID XPC_SERVICE_NAME BRAID_RELAY_FILE HTTP_PROXY HTTPS_PROXY ALL_PROXY
work=$(mktemp -d)
cd "$work"
cleanup_update_lab() {
  jobs -pr | xargs -r kill 2>/dev/null || true
  wait || true
  if [[ -f a/node.log && -f a/state/pending_core_upgrade.json ]]; then tail -20 a/node.log >&2; fi
  cd /
  rm -r -- "$work"
}
trap cleanup_update_lab EXIT
ip link set lo up
unshare -n sleep 240 &
other=$!
sleep .2
in_other_namespace() { nsenter -t "$other" -n -- "$@"; }
ip link add transport-a type veth peer name transport-b
ip link set transport-b netns "$other"
ip addr add 192.0.2.2/24 dev transport-a
ip link set transport-a up
in_other_namespace ip link set lo up
in_other_namespace ip addr add 192.0.2.3/24 dev transport-b
in_other_namespace ip link set transport-b up

mkdir a b
cp "$old" a/braid
cp "$old" a/braid.recovery
key_a=$("$old" keygen --out a/identity.key)
key_b=$("$old" keygen --out b/identity.key)
publisher=$("$old" release keygen --out publisher.key)
create_lab_profile() {
  cat > "$1/braid.yaml" <<EOF
node: $1
overlay: {ip: 10.173.77.$2, cidr: 10.173.77.0/24, hosts_sync: false}
mesh: {sync_metadata: false, sync_peers: false}
logging: {metrics: true}
update: {trusted_signers: ['$publisher']}
drivers: {direct: {enabled: true, listen: '0.0.0.0:39511', stun_enabled: false}}
peers:
  $3:
    ip: 10.173.77.$4
    pubkey: '$5'
    static_direct: ['192.0.2.$4:39511']
EOF
}
create_lab_profile a 2 b 3 "$key_b"
create_lab_profile b 3 a 2 "$key_a"
sha256sum a/identity.key a/braid.yaml >original.sha
nsenter -t "$other" -n -- "$old" up --config "$work/b/braid.yaml" --admin-sock "$work/b/sock" --no-ui >b/node.log 2>&1 &
peer_process=$!
a/braid up --config "$work/a/braid.yaml" --admin-sock "$work/a/sock" --no-open >a/node.log 2>&1 &
node=$!
wait_for_peer() {
  for _ in $(seq 1 40); do
    if "$old" doctor --live --admin-sock a/sock --peer b --json >health.json 2>/dev/null; then return; fi
    sleep .5
  done
  tail -15 a/node.log >&2
  return 1
}
wait_for_peer
nsenter -t "$other" -n -- python3 - <<'PY' &
import socket
with socket.socket() as s:
    s.bind(('10.173.77.3', 18273))
    s.listen()
    for _ in range(4):
        connection, _ = s.accept()
        connection.close()
PY
listener=$!
sleep .2
probe_application() {
  "$old" doctor --live --admin-sock a/sock --peer b --port 18273 --json >probe.json
  "$old" diagnose --admin-sock a/sock --peer b --port 18273 >report.json
  python3 - <<'PY'
import json
d=json.load(open('probe.json'))
assert d['ok'] and any(c['code']=='application_connected' for c in d['checks']), d
report=json.load(open('report.json'))
assert report['probe']['tcp_connected'] and report['probe']['tcp_connect_ms'] >= 0
assert report['probe']['fused_ms'] is not None
assert '10.173.77.' not in str(report) and '192.0.2.' not in str(report)
assert not {'peer', 'port', 'address'}.intersection(report['probe'])
print('authenticated probe, redacted export and overlay TCP OK, RTT %.2f ms' % d['fused_ms'])
PY
}
probe_application
"$old" release pack --key publisher.key --component core --drivers direct --rank 501 --binary "$new" --config a/braid.yaml >manifest.json
python3 - <<'PY'
import urllib.request as http, json
base="http://127.0.0.1:7735/api/"
def post(path,body):
    req=http.Request(base+path, json.dumps(body).encode(), {"Content-Type":"application/json"})
    return json.load(http.urlopen(req,timeout=80))
digest=json.load(open('manifest.json'))['sha256']
offer=post('updates/scan',{})['updates']['components'][0]['available']
assert offer['sha256']==digest and offer['is_upgrade'] and offer['compatible'], offer
result=post('updates/apply',{'component':'core','sha256':digest})
assert result['restart_required'] and not result['restart_triggered']
pending=json.load(open('a/state/pending_core_upgrade.json'))
assert pending['baseline']['reachable'] and pending['baseline']['tun']
PY
kill -TERM "$node"
wait "$node"
cmp a/braid "$new"
if [[ ${BRAID_TEST_FAIL_HEALTH-} == 1 ]]; then
  kill -TERM "$peer_process"
  wait "$peer_process"
fi
a/braid.recovery service-run --config "$work/a/braid.yaml" --admin-sock "$work/a/sock" --no-ui >>a/node.log 2>&1 &
node=$!
if [[ ${BRAID_TEST_FAIL_HEALTH-} == 1 ]]; then
  # The new engine must be running but unable to contact a previously healthy peer.
  for _ in $(seq 1 40); do
    if "$old" status --admin-sock a/sock --json >status.json 2>/dev/null; then break; fi
    sleep .5
  done
  python3 -c 'import json,sys; assert json.load(open("status.json"))["pid"] == int(sys.argv[1])' "$node"
  for _ in $(seq 1 110); do
    if ! kill -0 "$node" 2>/dev/null; then break; fi
    sleep 1
  done
  if kill -0 "$node" 2>/dev/null || wait "$node"; then
    echo "Expected a failed health check to stop the candidate" >&2
    exit 1
  fi
  test ! -e a/state/pending_core_upgrade.json
  python3 - <<'PY'
import json
d=json.load(open("a/state/last_core_upgrade.json"))
assert d['result']=='health_failed' and d['highest_rank']==501, d['result']
PY
  cmp a/braid "$old"
  sha256sum -c original.sha
  "$old" logs --config a/braid.yaml --json >events.json
  grep -q '"event":"update_rolled_back"' events.json
  echo "Unreachable peer triggered rollback and preserved profile and identity"
  exit 0
fi
wait_for_peer
for _ in $(seq 1 110); do
  if [[ ! -e a/state/pending_core_upgrade.json ]]; then break; fi
  kill -0 "$node"
  sleep 1
done
test ! -e a/state/pending_core_upgrade.json
python3 - <<'PY'
import json
d=json.load(open('a/state/last_core_upgrade.json'))
assert d['result']=='confirmed' and d['highest_rank']==501, d['result']
PY
probe_application
wait "$listener"
sha256sum -c original.sha
kill -TERM "$node"
wait "$node"
"$old" logs --config a/braid.yaml --json >events.json
grep -q '"event":"update_confirmed"' events.json
(cd a && "$old" release rollback --config braid.yaml --executable braid)
cmp a/braid "$old"
sha256sum -c original.sha
echo "Profile continuity, service confirmation and manual rollback OK"
