#!/usr/bin/env bash
# Use a disposable Linux network namespace with only loopback.
set -eu
[[ $(ip -o link show | wc -l) == 1 && $(id -u) == 0 ]] || exit 2
ip link set lo up
ip link add lan0 type dummy
ip link set lan0 up
ip addr add 10.44.1.1/24 brd + dev lan0
umask 077
x=$(mktemp -d);cd "$x"
pids=""
trap 'kill $pids 2>/dev/null || true; wait || true; cd /; rm -rf -- "$x"' EXIT
for i in 1 2;do
 mkdir "$i"
 "$BIN" init --config "$i/c.yaml" --name "qa-$i" --ip "10.173.87.$i" >/dev/null
 printf 'drivers:\n  direct:\n    listen: "0.0.0.0:3961%s"\n' "$i" >>"$i/c.yaml"
done
for i in 1 2;do
 j=$((3-i))
 "$BIN" join "$("$BIN" invite --config "$j/c.yaml" --endpoint "10.44.1.1:3961$j")" --config "$i/c.yaml" >/dev/null
 "$BIN" up --config "$i/c.yaml" --no-tun --no-ui --admin-sock "$x/$i/sock" >"$i/log" 2>&1 & pids="$pids $!"
done
sleep 4
"$BIN" ping qa-2 --count 3 --admin-sock "$x/1/sock" >before
cat before
grep -q '10.44.1.1.*3/3 replies' before
ip addr del 10.44.1.1/24 dev lan0
ip addr add 10.44.2.1/24 brd + dev lan0
sleep 19
"$BIN" ping qa-2 --count 3 --admin-sock "$x/1/sock" >after
cat after
grep -q '10.44.2.1.*3/3 replies' after
