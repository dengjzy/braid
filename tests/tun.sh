#!/usr/bin/env bash
# Run under unshare -Urn. Each peer gets a separate Linux network stack.
set -euo pipefail
[[ $(ip -o link show | wc -l) == 1 && $(id -u) == 0 ]]
b=$(realpath "$1")
mode=${2-}
if [[ -n $mode ]]; then
 [[ $mode == --continuity || $mode == --continuity-delay ]]
 [[ -n ${BRAID_TEST_OUTER_NETNS-} && $(readlink /proc/self/ns/net) != "$BRAID_TEST_OUTER_NETNS" ]]
 helper=$(realpath "$(dirname "$0")/continuity.py")
fi
umask 077
dir=$(mktemp -d)
cd "$dir"
trap 'jobs -pr | xargs -r kill 2>/dev/null || true; wait || true; cd /; rm -rf -- "$dir"' EXIT
if [[ -n $mode ]]; then
 # Only the verified, numeric result is emitted outside the lab.
 exec 3>&1 >setup.log 2>&1
 trap 'printf "tests/tun.sh:%d\n" "$LINENO" >&3' ERR
fi
ip link set lo up
ip addr add 192.0.2.1/32 dev lo
# The TUN subnet is independent of both the transport and Braid's default.
overlay=172.29.73
declare -A ns
run(){ local pid=${ns[$1]};shift;nsenter -t "$pid" -n -- "$@"; }
for i in 2 3;do
 unshare -n sleep 120 & ns[$i]=$!
 sleep .15
 ip link add v$i type veth peer name e$i
 ip link set e$i netns "${ns[$i]}"
 ip addr add 192.0.2.1/32 peer 192.0.2.$i dev v$i
 ip link set v$i up
 run $i ip link set lo up
 run $i ip addr add 192.0.2.$i/32 peer 192.0.2.1 dev e$i
 run $i ip link set e$i up
 run $i ip route add default via 192.0.2.1
 mkdir "$i"
 "$b" init --config "$i/c.yaml" --name "qa-$i" --cidr "$overlay.0/24" --ip "$overlay.$i" >/dev/null
 sed -i '/^overlay:/a\  hosts_sync: false' "$i/c.yaml"
 printf 'drivers:\n  direct:\n    listen: "0.0.0.0:39511"\n    stun: "192.0.2.1:3478"\n' >>"$i/c.yaml"
done
echo 1 >/proc/sys/net/ipv4/ip_forward
python3 -u - <<'PY' &
import socket,struct
s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM)
s.bind(('192.0.2.1',3478))
while True:
    b,(ip,p)=s.recvfrom(1024)
    if len(b)==20:
        v=struct.pack('!HHHHI',32,8,1,p^0x2112,int.from_bytes(socket.inet_aton(ip),'big')^0x2112a442)
        s.sendto(bytes.fromhex('0101000c')+b[4:]+v,(ip,p))
PY
"$b" pair key master
"$b" pair serve 192.0.2.1:39910 master & srv=$!
sleep .3
run 2 "$b" pair offer 2/c.yaml code --server 192.0.2.1:39910 --key master & offer=$!
sleep .4
run 3 "$b" pair accept 3/c.yaml code
wait "$offer"
if [[ $mode == --continuity-delay ]]; then
 # Apply delay once in each direction, to both UDP and the TCP relay.
 for i in 2 3; do tc qdisc add dev "v$i" root netem delay 25ms; done
fi
for i in 2 3;do
 nsenter -t "${ns[$i]}" -n env BRAID_RELAY_FILE="$i/c.relay.json" "$b" up --config "$i/c.yaml" --no-ui --admin-sock "$dir/$i/sock" >"$i/out" 2>&1 &
done
sleep 9
if [[ -n $mode ]]; then
 if ! python3 -B "$helper" "$b" "${ns[2]}" "${ns[3]}" >&3 2>trace; then
  # Preserve failure locations for the runner, without messages or node output.
  sed -nE 's@^ *File ".*/tests/continuity\.py", line ([0-9]+).*@tests/continuity.py:\1@p' trace >&3
  exit 1
 fi
 exit 0
fi
check(){
 for i in 2 3;do
  j=$((5-i))
  run "$i" ip -j route get "$overlay.$j" | python3 -c '
import json,sys
route = json.load(sys.stdin)[0]
assert route["dev"].startswith("braid") and route["prefsrc"] == sys.argv[1]
print("Overlay route OK", route["dev"], route["prefsrc"])
' "$overlay.$i"
  run "$i" ping -q -c 5 -s 1024 -W 1 -i .2 "$overlay.$j" | tee ping
  grep -q '5 received' ping
 done
}
for i in 2 3;do cat "$i/out"|tail -4;done
"$b" ping qa-3 --count 3 --admin-sock "$dir/2/sock" | tee links
grep -q 'direct/192.0.2.3:39511 .*3/3' links
echo 'Direct only'
kill "$srv"
sleep 5
check
"$b" pair serve 192.0.2.1:39910 master &
sleep 6
echo 'Block forwarded UDP, keep TCP relay'
iptables -I FORWARD -p udp -j DROP
sleep 10
check
