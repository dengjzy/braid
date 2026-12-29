"""Run in a disposable Linux namespace with only loopback enabled."""
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
import urllib.request

import socket
assert {name for _, name in socket.if_nameindex()} == {"lo"}
app = Path(sys.argv[1]).resolve() / "bin/braid"
providers = {
    "tailscale": "auth_key_file: key",
    "netbird": "setup_key_file: key",
    "zerotier": "network_id: '8056c2e21c000001'",
}
for chosen in [(), ("tailscale",), ("netbird",), ("zerotier",), tuple(providers)]:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        args = [app, "desktop", "--profile", root, "--no-open", "--mode"]
        subprocess.run(args + ["check"], check=True, stdout=subprocess.DEVNULL)
        key = "invalid-offline-test-key"
        (root / "key").write_text(key)
        if chosen:
            with (root / "braid.yaml").open("a") as f:
                f.write("drivers:\n")
                for name in chosen:
                    f.write(f"  {name}:\n    {providers[name]}\n")
        log = root / "output"
        with log.open("w") as f:
            proc = subprocess.Popen(args + ["panel"], stdout=f, stderr=f)
            try:
                for _ in range(100):
                    time.sleep(0.1)
                    match = re.search(r"Braid panel: (http://127.0.0.1:\d+/)", log.read_text())
                    if match:
                        break
                assert match, log.read_text()[-500:]
                time.sleep(1.5)
                components = json.load(urllib.request.urlopen(match[1] + "api/components", timeout=5))
                if not chosen and "channel_profile: embedded" in (app.parents[1] / "manifest.lock").read_text():
                    panel = json.load(urllib.request.urlopen(match[1] + "api/config", timeout=5))
                    print("Panel drivers", sorted(panel["available_drivers"]), flush=True)
                    assert set(panel["available_drivers"]) == {"direct", "easytier", "vnt", *providers}
                states = {c["driver"]: c["state"] for c in components}
                print(chosen, states, flush=True)
                assert {c["driver"] for c in components if c["state"] != "disabled"} == {"direct", *chosen}
                assert not any(c["online"] for c in components if c["driver"] in chosen)
                maps = Path(f"/proc/{proc.pid}/maps").read_text()
                assert "libbraid-netbird.so" not in maps
                assert "libzt.so" not in maps
                assert (root / "state/tailscale/tailscale-rs/identity.json").is_file() == ("tailscale" in chosen)
                assert key not in log.read_text() + str(components)
            finally:
                proc.terminate()
                try:
                    proc.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()
                    raise
