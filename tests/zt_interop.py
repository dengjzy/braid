"""Offline ZeroTier One reference lab, invoked by tests/agent.py.

The controller, root, native TAP client and Rust adapter have separate network
namespaces. Only test identities created here are used. The bridge has no uplink.
"""
from contextlib import ExitStack
import ipaddress
import json
import os
from pathlib import Path
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request

HERE = Path(__file__).resolve()
NET_NS = "/proc/self/ns/net"
TEST_NET = ipaddress.ip_network("10.45.22.0/24")
SIZES = (32, 512, 1380)


def require(value, message):
    if not value:
        raise RuntimeError(message)


def run(*args, **kwargs):
    return subprocess.run(args, check=True, capture_output=True, text=True,
                          timeout=15, **kwargs).stdout


def wait_for(callback, seconds, step):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        try:
            result = callback()
            if result:
                return result
        except (OSError, subprocess.CalledProcessError, ValueError):
            pass
        time.sleep(0.1)
    raise RuntimeError(step)


def spawn(stack, *args, env=None, quiet=True):
    output = subprocess.DEVNULL if quiet else None
    process = subprocess.Popen(args, env=env, stdin=subprocess.DEVNULL,
                               stdout=output, stderr=output)

    def stop():
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=3)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()

    stack.callback(stop)
    return process


def machine(stack, name, suffix):
    holder = spawn(stack, "unshare", "-n", "sleep", "360")
    ns = ["nsenter", "-t", str(holder.pid), "-n", "--"]
    wait_for(lambda: os.readlink(f"/proc/{holder.pid}/ns/net") != os.readlink(NET_NS),
             4, "creating test namespace")
    run("ip", "link", "add", name, "type", "veth", "peer", "name", "enlab")
    run("ip", "link", "set", name, "master", "enbridge", "up")
    run("ip", "link", "set", "enlab", "netns", str(holder.pid))
    run(*ns, "ip", "link", "set", "lo", "up")
    run(*ns, "ip", "addr", "add", f"10.98.1.{suffix}/24", "dev", "enlab")
    run(*ns, "ip", "link", "set", "enlab", "up")
    return ns


def daemon(stack, home, ns, moon, *, split_config=False):
    (home / "moons.d").mkdir()
    shutil.copyfile(moon, home / "moons.d" / moon.name)
    settings = {"portMappingEnabled": False, "allowTcpFallbackRelay": False}
    config = {"settings": settings}
    if split_config:
        # Force the reference controller to split even compressed replies.
        config["physical"] = {"10.98.1.0/24": {"mtu": 640}}
    (home / "local.conf").write_text(json.dumps(config))
    process = spawn(stack, *ns, "zerotier-one", "-U", "-p9993", home)

    def cli(*args):
        require(process.poll() is None, "reference node exited")
        return run(*ns, "zerotier-cli", f"-D{home}", "-j", *args)

    status = wait_for(lambda: json.loads(cli("info")), 12, "reference node startup")
    return status["address"], cli, process


def network(home, controller):
    nid = controller + "0000ab"
    data = {
        "name": "offline", "private": False,
        "routes": [{"target": "10.45.22.0/24", "via": None}],
        "v4AssignMode": {"zt": True},
        "ipAssignmentPools": [{"ipRangeStart": "10.45.22.10", "ipRangeEnd": "10.45.22.88"}],
        "rules": [{"type": "ACTION_ACCEPT"}],
    }
    # Use only the local controller created in this empty namespace.
    headers = {"X-ZT1-Auth": (home / "authtoken.secret").read_text().strip(),
               "Content-Type": "application/json"}
    req = urllib.request.Request("http://127.0.0.1:9993/controller/network/" + nid,
                                 headers=headers, data=json.dumps(data).encode())
    client = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with client.open(req, timeout=5) as response:
        require(json.load(response)["id"] == nid, "controller setup")
    return nid


def identity(home):
    run("zerotier-idtool", "generate", home / "identity.secret", home / "identity.public")


def local_moon(base, root):
    identity(root)
    config = json.loads(run("zerotier-idtool", "initmoon", root / "identity.public"))
    config["roots"][0]["stableEndpoints"] = ["10.98.1.2/9993"]
    path = base / "moon.json"
    path.write_text(json.dumps(config))
    run("zerotier-idtool", "genmoon", path, cwd=base)
    path.unlink()
    return next(base.glob("*.moon"))


def native_udp(directory, address, scenario):
    names = {line.split(":", 1)[0].strip()
             for line in Path("/proc/net/dev").read_text().splitlines()[2:]}
    require("enlab" in names and ipaddress.ip_address(address) in TEST_NET,
            "expected isolated native peer")
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        sock.bind((address, 7734))
        (directory / "listening").touch()
        if not scenario.endswith("native-first"):
            while True:
                data, peer = sock.recvfrom(1500)
                if len(data) in SIZES and peer[1] == 7734:
                    sock.sendto(data, peer)
        ip = wait_for(lambda: (directory / "ready").read_text(), 60, "Rust startup")
        require(ipaddress.ip_address(ip) in TEST_NET, "expected isolated Rust peer")
        sock.connect((ip, 7734))
        sock.settimeout(1)
        warm = b"?" * 32
        for _ in range(17):
            sock.send(warm)
            try:
                if sock.recv(1500) == warm:
                    break
            except (socket.timeout, ConnectionError):
                continue
        else:
            raise RuntimeError("cold native ARP resolution")
        # A slow first lookup can release multiple queued warmup datagrams.
        for size in SIZES:
            payload = secrets.token_bytes(size)
            sock.send(payload)
            data = sock.recv(1500)
            while data == warm:
                data = sock.recv(1500)
            require(data == payload, "wrong reply on native UDP socket")
        (directory / "done").touch()


def lab(outside, binary, scenario):
    require(os.getuid() == 0 and os.readlink(NET_NS) != outside and
            [d["ifname"] for d in json.loads(run("ip", "-j", "link"))] == ["lo"],
            "expected a fresh unshared user/network namespace")
    os.umask(0o077)
    with ExitStack() as stack:
        base = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        root, control, native, rust = [base / n for n in ("root", "controller", "native", "rust")]
        for home in [root, control, native, rust]:
            home.mkdir()
        run("ip", "link", "set", "lo", "up")
        run("ip", "link", "add", "enbridge", "type", "bridge")
        run("ip", "addr", "add", "10.98.1.1/24", "dev", "enbridge")
        run("ip", "link", "set", "enbridge", "up")
        root_ns = machine(stack, "rootv", 2)
        native_ns = machine(stack, "nativev", 3)
        rust_ns = machine(stack, "rustv", 4)
        moon = local_moon(base, root)
        _, _, root_process = daemon(stack, root, root_ns, moon)
        controller, _, controller_process = daemon(stack, control, [], moon,
                                                  split_config=scenario == "renew")
        nid = network(control, controller)
        identity(rust)
        shutil.copyfile(root / "identity.public", rust / "moon.public")
        (rust / "network").write_text(nid)
        root_only = scenario in ("root-only", "standby-only")
        if scenario in ("rust-pair", "idle-p2p") or root_only:
            (rust / "second").mkdir()
            identity(rust / "second")
        elif scenario != "expire":
            _, cli, _ = daemon(stack, native, native_ns, moon)
            cli("join", nid)

            def address():
                return next((ip.split("/")[0] for n in json.loads(cli("listnetworks"))
                             if n["id"] == nid and n["status"] == "OK" and not n["portError"]
                             for ip in n["assignedAddresses"] if "." in ip), None)

            ip = wait_for(address, 30, "native TAP configuration")
            (rust / "target").write_text(ip)
            peer = spawn(stack, *native_ns, sys.executable, "-B", HERE, "--peer",
                         os.readlink(NET_NS), rust, ip, scenario)
            wait_for(lambda: (rust / "listening").exists(), 5, "binding native UDP")
        env = dict(PATH=os.environ["PATH"], BRAID_OUTSIDE_NET=outside,
                   BRAID_ZT_LAB=str(rust), BRAID_ZT_CASE=scenario)
        test = spawn(stack, *rust_ns, binary, "--ignored", "--show-output", "--exact", "lab::official_udp",
                     env=env, quiet=False)
        if scenario == "idle-p2p":
            wait_for(lambda: (rust / "direct-ready").exists() or test.poll() is not None,
                     130, "direct path warmup")
            require((rust / "direct-ready").exists(), "no bidirectional direct path")
            require(root_process.poll() is None, "root exited before warmup")
            root_process.terminate()
            root_process.wait(timeout=5)
            (rust / "root-stopped").touch()
        if scenario == "expire" or root_only:
            wait_for(lambda: (rust / "configured").exists() or test.poll() is not None,
                     50, "initial Rust configuration")
            require((rust / "configured").exists(), "no signed configuration")
            # Stop only this lab's controller. Keep the root and client alive.
            require(controller_process.poll() is None, "controller exited early")
            controller_process.terminate()
            controller_process.wait(timeout=5)
            if root_only:
                require(root_process.poll() is None, "root exited before discovery")
                (rust / "controller-stopped").touch()
        require(test.wait(timeout=295) == 0, "ZeroTier test failed")
        if root_only:
            require(root_process.poll() is None, "root exited during discovery")
        if scenario.endswith("native-first"):
            require(peer.wait(timeout=3) == 0 and (rust / "done").exists(), "incomplete echoes")
    print("verified", scenario)


if __name__ == "__main__":
    if sys.argv[1] == "--peer":
        require(os.readlink(NET_NS) != sys.argv[2], "missing native namespace")
        native_udp(Path(sys.argv[3]), sys.argv[4], sys.argv[5])
    else:
        lab(*sys.argv[1:])
