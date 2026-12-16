"""Opt-in channel checks. Use a private network namespace for local controls."""
import os
import secrets
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path

import yaml

os.umask(0o077)
binary = os.path.abspath(sys.argv[1])
mode = sys.argv[2]
assert mode in ('vnt', 'easytier', 'both')
key = secrets.token_hex(12)
password = secrets.token_hex(12)


def address(channel, i):
    subnet = 25 if channel == 'vnt' else 26
    return f'10.214.{subnet}.{11+i}'


def driver(channel, i):
    ip = address(channel, i)
    if channel == 'vnt':
        return dict(ip=ip, server=os.environ['VNT_SERVER'], password=password,
                    device_id=secrets.token_hex(8), token=key)
    entry = os.getenv('ET_SERVER', 'tcp://public.easytier.top:11010')
    peers = [entry] if i or not os.getenv('ET_SERVER') else []
    return dict(ip=ip+'/24', network_name=key, network_secret=password,
                peers=peers, listeners=[f'udp://127.0.0.1:{39230+i}'], stun_servers=[])


def probe(paths, channels):
    passed = True
    for i, p in enumerate(paths):
        output = sp.check_output([binary, 'ping', paths[1-i].name, '--admin-sock',
                                  p/'s', '--count', '3'], timeout=30, text=True)
        print(output, flush=True)
        for prefix in channels + ['fused']:
            if not any(prefix in line and '3/3 replies' in line for line in output.splitlines()):
                passed = False
    return passed


with tempfile.TemporaryDirectory() as d:
    paths = [Path(d)/n for n in ['qa-a','qa-b']]
    channels = ['vnt', 'easytier'] if mode == 'both' else [mode]
    procs = []
    try:
        if 'vnt' in channels and os.getenv('VNTS'):
            procs.append(sp.Popen([os.path.abspath(os.environ['VNTS']), '--port','29872',
                         '--gateway','10.214.25.1','--netmask','255.255.255.0',
                         '--white-token',key,'--log-path','/dev/null'], cwd=d,
                         stdout=sp.DEVNULL, stderr=sp.DEVNULL))
            time.sleep(1)
        for i, p in enumerate(paths):
            p.mkdir()
            sp.run([binary, 'init', '--config', p/'c.yaml', '--name', p.name, '--ip',
                    f'10.173.87.{i+1}'], check=True, stdout=sp.DEVNULL)
        for i, p in enumerate(paths):
            other = paths[1-i]
            t = sp.check_output([binary, 'invite', '--config', other/'c.yaml'], text=True).strip()
            sp.run([binary,'join','--config',p/'c.yaml',t], stdout=sp.DEVNULL, check=True)
            cfg = yaml.safe_load((p/'c.yaml').read_text())
            peer = cfg['peers'][other.name]
            peer.pop('static_direct', None)
            peer['underlay'] = {c: [address(c,1-i)+':7733'] for c in channels}
            cfg['drivers'] = {'direct': {'enabled':False}}
            for c in channels:
                cfg['drivers'][c] = dict(enabled=True, driver_config=driver(c,i))
            (p/'c.yaml').write_text(yaml.safe_dump(cfg))
            procs.append(sp.Popen([binary,'up','--no-tun','--no-ui','--admin-sock',
                                    p/'s','--config',p/'c.yaml'], stdout=sp.DEVNULL,
                                   stderr=sp.DEVNULL))
        time.sleep(18)
        if not probe(paths, channels):
            raise SystemExit('channel failed to establish a verified path')
        if mode == 'both' and os.getenv('VNTS'):
            print('Stopping test VNT server', flush=True)
            procs[0].terminate()
            procs[0].wait(timeout=5)
            time.sleep(10)
            if not probe(paths, ['easytier']):
                raise SystemExit('failover failed')
    finally:
        for proc in procs:
            proc.terminate()
            try:
                proc.wait(timeout=3)
            except sp.TimeoutExpired:
                proc.kill()
                proc.wait()
