"""Single TCP connection across UDP loss in the disposable tun.sh lab."""
from contextlib import contextmanager
import json
import os
import signal
import socket
import subprocess as sp
import sys
import time

BEFORE, AFTER = 10, 20
PAYLOAD = 16 * 1024  # Force bulk segments, not just duplicated small packets.
RELAY = "direct/tcp-relay"
SERVER = ("172.29.73.3", 18273)


def require(ok):
    if not ok:
        raise RuntimeError("continuity check failed")


def deadline_expired(signum, frame):
    raise TimeoutError("continuity lab timed out")


def serve():
    with socket.socket() as listener:
        listener.settimeout(15)
        listener.bind(SERVER)
        listener.listen(1)
        print("ready", flush=True)
        conn, _ = listener.accept()
        listener.close()  # A second connection cannot rescue this run.
        conn.settimeout(15)
        with conn, conn.makefile("rb") as stream:
            for _ in range(BEFORE + AFTER):
                frame = stream.read(PAYLOAD)
                require(len(frame) == PAYLOAD)
                conn.sendall(frame)


def measure():
    replies = []
    with socket.socket() as conn:
        conn.settimeout(15)
        conn.bind(("172.29.73.2", 0))
        conn.connect(SERVER)
        with conn.makefile("rb") as stream:
            for seq in range(BEFORE + AFTER):
                frame = bytes(range(seq, seq + 128)) * (PAYLOAD // 128)
                if seq == BEFORE:
                    print("cut", flush=True)
                    cut = int(input())  # Shared monotonic clock, separate network stacks.
                elif seq:
                    time.sleep(0.05)
                conn.sendall(frame)
                require(stream.read(PAYLOAD) == frame)
                replies.append(time.monotonic_ns())
    gap = max(b - a for a, b in zip(replies, replies[1:]))
    print(gap, replies[BEFORE] - cut)


@contextmanager
def endpoint(ns, role):
    child = sp.Popen([*ns, sys.executable, "-B", __file__, role],
                     stdin=sp.PIPE, stdout=sp.PIPE, text=True)
    try:
        yield child
    finally:
        if child.poll() is None:
            child.kill()
        child.wait()


def run(binary, left, right):
    outer = os.environ["BRAID_TEST_OUTER_NETNS"]
    stacks = {os.readlink(f"/proc/{pid}/ns/net") for pid in ("self", left, right)}
    require(outer and outer not in stacks and len(stacks) == 3)
    nodes = {i: ["nsenter", "-t", pid, "-n", "--"] for i, pid in [(2, left), (3, right)]}

    def cli(i, *args):
        return sp.check_output([binary, *args, "--admin-sock", f"{i}/sock"], text=True, timeout=8)

    def direct(i):
        return f"direct/192.0.2.{5-i}:39511"

    def check_routes():
        for i, ns in nodes.items():
            route = json.loads(sp.check_output(
                [*ns, "ip", "-j", "route", "get", f"172.29.73.{5-i}"]))[0]
            require(route["dev"].startswith("braid") and route["prefsrc"] == f"172.29.73.{i}")

    def elected(relayed):
        for i in nodes:
            peer = json.loads(cli(i, "status", "--json"))["peers"][f"qa-{5-i}"]
            up = {link["id"]: link for link in peer["links"] if link["state"] == "up"}
            if not peer["session_ids"] or not up.get(RELAY, {}).get("primary" if relayed else "backup"):
                return False
            if not relayed and not up.get(direct(i), {}).get("primary"):
                return False
        return True

    check_routes()
    for i in nodes:
        lines = cli(i, "ping", f"qa-{5-i}", "--count", "3").splitlines()
        verified = {row[1] for row in map(str.split, lines) if row[2:4] == ["3/3", "replies"]}
        require({direct(i), RELAY} <= verified)
    require(elected(False))
    with endpoint(nodes[3], "serve") as server:
        require(server.stdout.readline() == "ready\n")
        with endpoint(nodes[2], "measure") as client:
            require(client.stdout.readline() == "cut\n")
            # Exclude a spontaneous path change during the first ten echoes.
            require(elected(False))
            sp.run(["iptables", "-I", "FORWARD", "-p", "udp", "-j", "DROP"], check=True)
            cut = time.monotonic_ns()
            out, _ = client.communicate(f"{cut}\n", timeout=20)
            require(client.returncode == 0 and server.wait(timeout=3) == 0)
            gap, recovery = map(int, out.split())
    require(0 < recovery <= gap)
    deadline = time.monotonic() + 10
    while not elected(True):
        require(time.monotonic() < deadline)
        time.sleep(0.2)
    # The very first rule is the one we installed in this fresh router.
    rule = sp.check_output(["iptables", "-nvx", "-L", "FORWARD", "1"], text=True).split()
    require(rule[2] == "DROP" and rule[3] in ("17", "udp") and int(rule[0]) > 0)
    check_routes()
    print(f"CONTINUITY_OK samples={BEFORE+AFTER} payload_bytes={PAYLOAD} "
          f"max_gap_ms={(gap+999999)//1000000} recovery_ms={(recovery+999999)//1000000}")


if __name__ == "__main__":
    if sys.argv[1:] == ["serve"]:
        serve()
    elif sys.argv[1:] == ["measure"]:
        measure()
    else:
        # Keep all endpoints in the runner's process group even on interruption.
        signal.signal(signal.SIGALRM, deadline_expired)
        signal.alarm(60)
        run(*sys.argv[1:])
