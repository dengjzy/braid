#!/usr/bin/env bash
# Run under unshare -Urn. Each peer gets a separate Linux network stack.
set -euo pipefail
[[ $(ip -o link show | wc -l) == 1 && $(id -u) == 0 ]]
b=$(realpath "$1")
umask 077
dir=$(mktemp -d)
cd "$dir"
trap 'jobs -pr | xargs -r kill 2>/dev/null || true; wait || true; cd /; rm -rf -- "$dir"' EXIT
ip link set lo up
ip addr add 192.0.2.1/32 dev lo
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
 "$b" init --config "$i/c.yaml" --name qa-$i --ip 10.173.87.$i >/dev/null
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
for i in 2 3;do
 nsenter -t "${ns[$i]}" -n env BRAID_RELAY_FILE="$i/c.relay.json" "$b" up --config "$i/c.yaml" --no-ui --admin-sock "$dir/$i/sock" >"$i/out" 2>&1 &
done
sleep 9
check(){
 for i in 2 3;do
  j=$((5-i))
  run "$i" ip route get 10.173.87.$j
  run "$i" ping -q -c 5 -s 1024 -W 1 -i .2 10.173.87.$j |tee ping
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
