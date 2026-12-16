#!/usr/bin/env bash
# Linux test only. Never configure an existing host network.
set -eu
[[ $(ip -o link show | wc -l) == 1 && $(id -u) == 0 ]] || exit 2
src=$(realpath "$(dirname "$0")")
ip link set lo up
ip addr add 192.0.2.1/32 dev lo
ip addr add 192.0.2.2/32 dev lo
ip link add lan0 type dummy
if [[ ${MULTI_STUN:-} ]]; then
 export STUN_LISTEN=192.0.2.2
 ip addr add 198.18.0.1/24 dev lan0
else
 ip addr add 10.44.0.1/24 dev lan0
fi
ip link set lan0 up
ip route add default dev lan0
umask 077
b=${BIN:-$CARGO_TARGET_DIR/debug/braid}
x=$(mktemp -d);cd "$x";echo "$x"
pids=""
trap 'kill $pids 2>/dev/null || true; wait || true; cd /; rm -rf -- "$x"' EXIT
mkdir a b
python3 "$src/nat.py" & pids="$!"
for i in 1 2;do
 n=a; [ $i = 2 ] && n=b
 $b init --config $n/c.yaml --name qa-$n --ip 10.173.87.$i >/dev/null
 printf 'drivers:\n  direct:\n    listen: "0.0.0.0:3951%s"\n' "$i" >>$n/c.yaml
 if [[ ${MULTI_STUN:-} ]];then
    echo "    stun_servers: [192.0.2.1:3477, 192.0.2.2:3478]" >>$n/c.yaml
 elif [ "${NAT:-}" ];then echo "    stun: 127.0.0.1:3478" >>$n/c.yaml;fi
done
if [ "${LAN:-}" ];then
 $b pair offer a/c.yaml code & off=$!;pids="$pids $off"
else
 $b pair key master
 serve(){ $b pair serve 127.0.0.1:39910 master & srv=$!;pids="$pids $srv"; sleep 0.25; }
 serve
 $b pair offer a/c.yaml code --server 127.0.0.1:39910 --key master & off=$!;pids="$pids $off"
fi
sleep .5
$b pair accept b/c.yaml code
wait $off
mkdir third
$b init --config third/c.yaml --name qa-c --ip 10.173.87.3 >/dev/null
cp third/c.yaml original
if timeout 2 "$b" pair accept third/c.yaml code;then exit 1;fi
cmp original third/c.yaml
echo "No second enrollment within two seconds"
python3 - <<'EOF'
import base64,json
d=json.loads(base64.urlsafe_b64decode(open('code').read()[7:]+'==='))
d['until']=0
open('expired','w').write('braid2:'+base64.urlsafe_b64encode(json.dumps(d).encode()).decode().rstrip('='))
EOF
if "$b" pair accept third/c.yaml expired 2>err;then exit 1;fi
grep 'invitation expired' err
cmp original third/c.yaml
for n in a b;do
 if [ -e $n/c.relay.json ];then export BRAID_RELAY_FILE=$n/c.relay.json;fi
 $b up --config $n/c.yaml --no-tun --no-ui --admin-sock "$x/$n/sock" >$n/out 2>&1 & pids="$pids $!"
done
if [ "${NAT:-}" ];then sleep 13;else sleep 4;fi
ping_peer(){
 "$b" ping qa-$2 --count 3 --admin-sock "$x/$1/sock" >ping
 cat ping
 grep -q 'fused .*3/3 replies' ping
 if [ -z "${LAN:-}" ];then grep -q 'tcp-relay .*3/3 replies' ping;fi
 if [ "${NAT:-}" ];then
    if [ -e block ];then grep -q '192.0.2.* 0/3 replies' ping
    else grep -q '192.0.2.* 3/3 replies' ping;fi
 fi
}
ping_peer a b
ping_peer b a
if [ -z "${LAN:-}" ];then
 if [ "${NAT:-}" ];then touch block; sleep 12; ping_peer a b;fi
 kill $srv;wait $srv || true;sleep 2;serve;sleep 7;ping_peer a b
fi
