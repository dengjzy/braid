#!/bin/bash
# Run as the invoking user. All routing and firewall changes stay in disposable namespaces.
set -eu
if [[ $EUID != 0 ]];then exec sudo -n unshare -nmpf --mount-proc bash "$0" "$@";fi
[[ $(ls /sys/class/net |wc -l) -ge 1 && $(ip -o link |wc -l) == 1 && -n "$SUDO_USER" ]] || exit 2
ip link set lo up
mount -t tmpfs tmpfs /run
mkdir -p /run/netns
ip link add wan type bridge
ip link set wan up
ip addr add 192.0.2.1/24 dev wan
for p in 33441 33442;do
 socat TCP-LISTEN:$p,bind=192.0.2.1,reuseaddr,fork TCP:127.0.0.1:$p &
done
for j in 2 3;do
 r=r$j
 h=h$j
 ip netns add $r
 ip netns add $h
 ip link add w$j type veth peer name ext netns $r
 ip link set w$j master wan up
 ip -n $r link add lan type veth peer name eth0 netns $h
 for dev in lan ext;do ip -n $r link set $dev up;done
 ip -n $r addr add 192.0.2.$j/24 dev ext
 ip -n $r addr add 10.55.0.1/24 dev lan
 ip netns exec $r sysctl -q -w net.ipv4.ip_forward=1
 ip netns exec $r iptables -t nat -A POSTROUTING -o ext -j MASQUERADE
 ip netns exec $r iptables -A INPUT -i ext -p udp -m conntrack --ctstate NEW -j DROP
 ip netns exec $r iptables -A FORWARD -i ext -m conntrack ! --ctstate ESTABLISHED,RELATED -j DROP
 for dev in lo eth0;do ip -n $h link set $dev up;done
 ip -n $h addr add 10.55.0.2/24 dev eth0
 ip -n $h route add default via 10.55.0.1
 for p in 33441 33442;do ip netns exec $h socat TCP-LISTEN:$p,bind=127.0.0.1,reuseaddr,fork TCP:192.0.2.1:$p & done
done
python3 -u - <<'PY' &
import socket,struct
s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM)
s.bind(('192.0.2.1',3478))
while True:
 data,(ip,port)=s.recvfrom(2048)
 if len(data)!=20:continue
 print('STUN',ip,port)
 attr=struct.pack('!HHHHI',32,8,1,port^0x2112,int.from_bytes(socket.inet_aton(ip),'big')^0x2112a442)
 s.sendto(bytes.fromhex('0101000c')+data[4:]+attr,(ip,port))
PY
if [[ ${3:-nat} == fallback ]];then
 for j in 2 3;do ip netns exec r$j iptables -I FORWARD -o ext -p udp ! -d 192.0.2.1 -j DROP;done
fi
python3 bundle/test-netbird.py "$1" "$2" "${3:-nat}"
