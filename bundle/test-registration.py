"""Check the production bridge against a rejecting NetBird reference server."""
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time

assert {name for _, name in socket.if_nameindex()} == {"lo"}
app = Path(sys.argv[1]).resolve() / "bin/braid"
with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    args = [app, "desktop", "--profile", root, "--no-open", "--mode"]
    subprocess.run(args + ["check"], check=True, stdout=subprocess.DEVNULL)
    (root / "key").write_text("00000000-0000-4000-8000-000000000001")
    log = root / "reference"
    with log.open("w") as output, (root / "client").open("w") as client:
        server = subprocess.Popen([sys.argv[2]], stdout=output)
        node = None
        try:
            for _ in range(100):
                if log.read_text().strip():
                    break
                time.sleep(.05)
            addr = log.read_text().strip()
            assert addr.startswith("127.0.0.1:")
            with (root / "braid.yaml").open("a") as f:
                f.write(f"drivers:\n  netbird:\n    setup_key_file: key\n    driver_config:\n      management_url: http://{addr}\n")
            node = subprocess.Popen(args + ["panel"], stdout=client, stderr=client)
            for _ in range(150):
                if "REGISTER" in log.read_text() or node.poll() is not None:
                    break
                time.sleep(.1)
            steps = log.read_text().splitlines()[1:]
            print(steps)
            assert steps[:2] == ["LOGIN", "REGISTER"]
            assert "00000000-0000-4000-8000-000000000001" not in (root / "client").read_text()
        finally:
            for p in (node, server):
                if p:
                    p.terminate()
                    try:
                        p.wait(timeout=8)
                    except subprocess.TimeoutExpired:
                        p.kill()
                        p.wait()
