#!/usr/bin/env bash
# Run inside a disposable Linux network namespace. No public assistance.
set -euo pipefail
[[ $(ip -o link show | wc -l) == 1 && $(id -u) == 0 ]] || exit 2
ip link set lo up
ip link add lan6 type dummy
ip link set lan6 up
umask 077
x=$(mktemp -d)
cd "$x"
pids=""
trap 'kill $pids 2>/dev/null || true; wait || true; cd /; rm -rf -- "$x"' EXIT
for i in 1 2;do
  ip -6 addr add "fd42::${i}/64" dev lan6 nodad
  mkdir "$i"
  "$BIN" init --config "$i/c.yaml" --name "node-$i" --ip "10.173.87.$i" >/dev/null
  printf 'drivers:\n  direct:\n    listen: "[fd42::%s]:3961%s"\n' "$i" "$i" >>"$i/c.yaml"
  "$BIN" up --config "$i/c.yaml" --no-tun --no-open --ui "127.0.0.1:1866$i" --admin-sock "$x/$i/sock" >"$i/log" 2>&1 &
  pids="$pids $!"
done
python3 - <<'PY'
import concurrent.futures, json, time, urllib.request
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
def pair(i,action,**fields):
    origin=f'http://127.0.0.1:1866{i}'
    req=urllib.request.Request(origin+'/api/pair',json.dumps(dict(action=action,**fields)).encode(),{'Origin':origin,'Content-Type':'application/json'})
    with opener.open(req,timeout=12) as r:
        return json.load(r)
for _ in range(50):
    try:
        invite=pair(1,'start')
        break
    except urllib.error.URLError:
        time.sleep(.1)
else:
    raise RuntimeError('no listener')
assert invite['code'].startswith('braid5:')
preview=pair(2,'previewJoin',code=invite['code'])['preview']
with concurrent.futures.ThreadPoolExecutor(1) as pool:
    future=pool.submit(pair,2,'join',code=invite['code'])
    for _ in range(45):
        state=pair(1,'poll',control=invite['control'])
        if state['state']=='pending':
            break
        time.sleep(.1)
    assert state['state']=='pending',state['state']
    assert state['device']['check'] in preview
    pair(1,'approve',control=invite['control'],request=state['device']['id'])
    assert future.result()['peer']=='node-1'
PY
sleep 4
for i in 1 2;do
  "$BIN" ping "node-$((3-i))" --count 3 --admin-sock "$x/$i/sock" >"$i/result"
  cat "$i/result"
  grep -q 'fd42:.*3/3 replies' "$i/result"
done
