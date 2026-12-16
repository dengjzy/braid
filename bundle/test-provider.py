"""Run with a dedicated reusable test key, never a system identity."""

import os
import re
import subprocess as sp
import sys
import time
from pathlib import Path

import yaml

os.umask(0o077)
app, key, root = (Path(s).resolve() for s in sys.argv[1:4])
mode = sys.argv[4]
assert mode in ("tailscale", "netbird") and key.is_file()
root.mkdir(mode=0o700, exist_ok=True)
assert not (root.stat().st_mode & 0o077)
nodes = [root / ("braid-verify-" + s) for s in ("a", "b")]


def cmd(*args):
    return sp.check_output(
        [app, *args], stderr=sp.DEVNULL, text=True, timeout=30
    ).strip()


def cli(n, *args):
    return cmd(*args, "--admin-sock", n / "admin")


tickets = []
ips = []
for n in nodes:
    c = n / "braid.yaml"
    if not c.exists():
        cmd("init", "--name", n.name, "--config", c)
    tickets.append(
        cmd("invite", "--config", c, "--endpoint", "127.0.0.1:7733").splitlines()[-1]
    )
for step in (0, 1):
    children = []
    with (root / "log").open("w") as log:
        try:
            for i, n in enumerate(nodes):
                c = n / "braid.yaml"
                data = yaml.safe_load(c.read_text())
                if not data.get("peers"):
                    cmd("join", tickets[1 - i], "--config", c)
                    data = yaml.safe_load(c.read_text())
                config = (
                    {"auth_key_file": str(key), "driver_config": {"ephemeral": True}}
                    if mode == "tailscale"
                    else {"setup_key_file": str(key)}
                )
                data["drivers"] = {"direct": {"enabled": False}, mode: config}
                for peer in data["peers"].values():
                    peer.pop("static_direct", None)
                    peer["underlay"] = {
                        mode: [ips[1 - i] if step else "192.0.2.1:7733"]
                    }
                c.write_text(yaml.safe_dump(data))
                (n / "admin").unlink(missing_ok=True)
                children.append(
                    sp.Popen(
                        [
                            app,
                            "up",
                            "--no-ui",
                            "--no-tun",
                            "--config",
                            c,
                            "--admin-sock",
                            n / "admin",
                        ],
                        stdout=log,
                        stderr=log,
                    )
                )
                if not step:
                    for _ in range(45):
                        time.sleep(1)
                        assert children[i].poll() is None
                        if not (n / "admin").exists():
                            continue
                        matched = re.search(
                            r"(?m)^"
                            + mode
                            + r" +running +yes +\d+ +\d+ +(\d+\.\d+\.\d+\.\d+:\d+)",
                            cli(n, "components"),
                        )
                        if matched:
                            ips.append(matched[1])
                            print(mode, n.name, "online", flush=True)
                            break
                    else:
                        print(
                            [
                                s[:32]
                                for s in cli(n, "components").splitlines()
                                if s.startswith(mode)
                            ]
                        )
                        raise RuntimeError("no authorized endpoint")
            if step:
                for _ in range(60):
                    time.sleep(1)
                    if all(
                        (n / "admin").exists() and "primary" in cli(n, "status")
                        for n in nodes
                    ):
                        break
                failed = []
                for i, n in enumerate(nodes):
                    out = cli(n, "ping", nodes[1 - i].name, "--count", "5")
                    print(out.replace(ips[1 - i], "peer"), flush=True)
                    if not re.search(mode + r"/.*\b5/5 replies", out) or not re.search(
                        r"fused +5/5 replies", out
                    ):
                        failed.append(n.name)
                assert not failed, failed
        finally:
            for child in children:
                child.terminate()
                try:
                    child.wait(timeout=6)
                except sp.TimeoutExpired:
                    child.kill()
                    child.wait()
