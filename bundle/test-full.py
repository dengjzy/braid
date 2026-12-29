"""Linux: python3 bundle/test-full.py /path/to/braid /path/to/vnts"""

import os
import re
import secrets
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path

import yaml

app, server = [Path(s).resolve(strict=True) for s in sys.argv[1:]]
ns = os.readlink("/proc/self/ns/net")
if "FULL_PARENT_NET" not in os.environ:
    os.environ["FULL_PARENT_NET"] = ns
    os.execvp("unshare", ["unshare", "-Urn", sys.executable, *sys.argv])
assert ns != os.environ["FULL_PARENT_NET"] and os.listdir("/sys/class/net")
assert len(sp.check_output(["ip", "-o", "link"]).splitlines()) == 1


def cmd(*args):
    return sp.check_output(args, text=True, timeout=30).strip()


def stop(p):
    p.terminate()
    try:
        p.wait(timeout=5)
    except sp.TimeoutExpired:
        p.kill()
        p.wait()


def test(root, other, mode):
    secret = secrets.token_hex(16)
    children, invites = [], []
    nodes = [root / name for name in ("alpha", "beta")]
    addrs = ["192.0.2.2", "192.0.2.3"]
    if mode != "direct":
        addrs = [f"10.26.0.{i}" for i in (2, 3)]
    with (root / "log").open("w") as log:
        try:
            for node in nodes:
                c = node / "braid.yaml"
                cmd(app, "init", "--name", node.name, "--config", c)
                invites.append(
                    cmd(
                        app, "invite", "--config", c, "--endpoint", "192.0.2.2:7733"
                    ).splitlines()[-1]
                )
            for i, node in enumerate(nodes):
                c = node / "braid.yaml"
                cmd(app, "join", invites[1 - i], "--config", c)
                data = yaml.safe_load(c.read_text())
                drivers = {
                    "direct": {"enabled": mode == "direct", "listen": "0.0.0.0:7733"}
                }
                (node / "secret").write_text(secret)
                if mode == "easytier":
                    drivers[mode] = {
                        "enabled": True,
                        "network_name": "test",
                        "secret_file": "secret",
                        "ip": addrs[i],
                        "listen_port": 7733,
                        "peers": ["udp://192.0.2.2:11010"] if i else [],
                        "driver_config": {
                            "listeners": ["udp://0.0.0.0:11010"],
                            "stun_servers": [],
                        },
                    }
                if mode == "vnt":
                    drivers[mode] = {
                        "enabled": True,
                        "token_file": "secret",
                        "ip": addrs[i],
                        "listen_port": 7733,
                        "driver_config": {
                            "server": "192.0.2.2:29872",
                            "device_id": secrets.token_hex(12),
                            "stun_servers": [],
                        },
                    }
                data["drivers"] = drivers
                for peer in data["peers"].values():
                    peer.pop("static_direct", None)
                    if mode == "direct":
                        peer["static_direct"] = [addrs[1 - i] + ":7733"]
                    else:
                        peer["underlay"] = {mode: [addrs[1 - i] + ":7733"]}
                c.write_text(yaml.safe_dump(data))
                prefix = ["nsenter", "-t", str(other.pid), "-n"] if i else []
                children.append(
                    sp.Popen(
                        [
                            *prefix,
                            app,
                            "up",
                            "--no-ui",
                            "--no-tun",
                            "--config",
                            c,
                            "--admin-sock",
                            node / "admin",
                        ],
                        stdout=log,
                        stderr=log,
                    )
                )
            for _ in range(35):
                time.sleep(1)
                assert all(p.poll() is None for p in children)
                if all(
                    (n / "admin").exists()
                    and "primary" in cmd(app, "status", "--admin-sock", n / "admin")
                    for n in nodes
                ):
                    break
            for i, node in enumerate(nodes):
                out = cmd(
                    app,
                    "ping",
                    nodes[1 - i].name,
                    "--count",
                    "5",
                    "--admin-sock",
                    node / "admin",
                )
                print(out, flush=True)
                assert (
                    re.search(mode + r"/.*\b5/5 replies", out) and "fused  5/5" in out
                )
        except Exception:
            print((root / "log").read_text()[-900:].replace(secret, "[redacted]"))
            raise
        finally:
            for child in children:
                stop(child)


with tempfile.TemporaryDirectory() as tmp:
    other = sp.Popen(["unshare", "-n", "sleep", "240"])
    try:
        for _ in range(100):
            if os.readlink(f"/proc/{other.pid}/ns/net") != ns:
                break
            time.sleep(0.02)
        assert os.readlink(f"/proc/{other.pid}/ns/net") != ns
        cmd(
            "ip",
            "link",
            "add",
            "dev",
            "end0",
            "type",
            "veth",
            "peer",
            "name",
            "end1",
            "netns",
            str(other.pid),
        )
        for i, prefix in enumerate([[], ["nsenter", "-t", str(other.pid), "-n"]]):
            cmd(*prefix, "ip", "link", "set", "lo", "up")
            cmd(*prefix, "ip", "addr", "add", f"192.0.2.{2 + i}/24", "dev", f"end{i}")
            cmd(*prefix, "ip", "link", "set", f"end{i}", "up")
        relay = sp.Popen(
            [
                server,
                "--port",
                "29872",
                "--gateway",
                "10.26.0.1",
                "--netmask",
                "255.255.255.0",
                "--log-path",
                "/dev/null",
            ],
            cwd=tmp,
            stdout=sp.DEVNULL,
            stderr=sp.DEVNULL,
        )
        try:
            for mode in ("direct", "easytier", "vnt"):
                assert relay.poll() is None
                root = Path(tmp) / mode
                root.mkdir()
                test(root, other, mode)
        finally:
            stop(relay)
    finally:
        stop(other)
