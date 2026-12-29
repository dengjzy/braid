#!/usr/bin/env python3
"""UB-WAN: one bounded TCP exchange between two explicitly paired Braid nodes."""
import argparse
from contextlib import closing
import http.client
import ipaddress
import json
import socket
import sys
import time

PORT = 18273
SAMPLES = 120
PAYLOAD = 16384
INTERVAL = 0.25
CHANNELS = ("direct", "tailscale", "netbird", "zerotier", "easytier", "vnt")
NETWORKS = tuple(map(ipaddress.IPv4Network, ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16")))


def overlay(value):
    address = ipaddress.IPv4Address(value)
    if not isinstance(value, str) or str(address) != value or not any(address in n for n in NETWORKS):
        raise ValueError("expected a private overlay IPv4 address")
    return value


def api(resource):
    # No environment proxies, redirects, credentials or remote management calls.
    with closing(http.client.HTTPConnection("127.0.0.1", 7747, timeout=5)) as client:
        client.request("GET", "/api/v1/" + resource)
        response = client.getresponse()
        data = response.read(8 * 1024 * 1024 + 1)
        if response.status != 200 or len(data) > 8 * 1024 * 1024:
            raise ValueError("unavailable read API")
        return json.loads(data)


def snapshot(peer, expected):
    local = overlay(api("status")["overlay_ip"])
    rows = [d for d in api("devices") if d["overlay_ip"] == peer]
    if local == peer or len(rows) != 1:
        raise ValueError("expected one paired peer")
    primary, = [path["channel"] for path in rows[0]["paths"]
                if path["state"] == "up" and path["primary"] is True]
    if primary not in CHANNELS or (expected and expected != primary):
        raise ValueError("unexpected primary channel")
    return local, primary


def transfer(conn, client, result):
    """Both ends validate every frame. Only the requesting side measures timing."""
    delays, gaps = [], []
    last = None
    deadline = time.monotonic() + 120
    for seq in range(SAMPLES):
        frame = b"BraidWAN" + seq.to_bytes(4, "big") + bytes([seq]) * (PAYLOAD - 12)
        if client and seq:
            time.sleep(INTERVAL)
        start = time.monotonic()
        end = min(start + 15, deadline)

        def remaining():
            wait = end - time.monotonic()
            if wait <= 0:
                raise TimeoutError
            conn.settimeout(wait)

        if client:
            remaining()
            conn.sendall(frame)
        received = bytearray()
        while len(received) < PAYLOAD:
            remaining()
            piece = conn.recv(PAYLOAD - len(received))
            if not piece:
                raise EOFError
            received.extend(piece)
        if received != frame:
            raise ValueError("invalid frame")
        if not client:
            remaining()
            conn.sendall(frame)
        finished = time.monotonic()
        if finished > end:
            raise TimeoutError
        result["samples"] = seq + 1
        if client:
            delays.append(finished - start)
            if last is not None:
                gaps.append(finished - last)
            last = finished
    # Let the client close first so the fixed listener port can be reused next run.
    conn.settimeout(5)
    if client:
        conn.shutdown(socket.SHUT_WR)
        delays.sort()
        result.update(p50_echo_ms=round(delays[(len(delays) - 1) // 2] * 1000, 2),
                      p95_echo_ms=round(delays[(len(delays) * 95 - 1) // 100] * 1000, 2),
                      max_gap_ms=round(max(gaps) * 1000, 2))
    elif conn.recv(1):
        raise ValueError("unexpected extra frame")


def run(role, peer, expected=None):
    result = dict(id="UB-WAN", role=role, samples=0, payload_bytes=PAYLOAD, phase="preflight")
    try:
        local, result["primary_before"] = snapshot(overlay(peer), expected)
        result["phase"] = "bind"
        client = role == "measure"
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
            if not client and hasattr(socket, "SO_EXCLUSIVEADDRUSE"):
                sock.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
            sock.bind((local, 0 if client else PORT))
            if client:
                result["phase"] = "connect"
                sock.settimeout(15)
                sock.connect((peer, PORT))
                result["phase"] = "exchange"
                print("Connected. Measuring one TCP stream.", file=sys.stderr, flush=True)
                transfer(sock, True, result)
            else:
                sock.listen(1)
                sock.settimeout(120)
                result["phase"] = "accept"
                print("Ready for one paired peer.", file=sys.stderr, flush=True)
                conn, address = sock.accept()
                with conn:
                    sock.close()
                    if address[0] != peer:
                        raise ValueError("unexpected peer")
                    result["phase"] = "exchange"
                    transfer(conn, False, result)
        result["phase"] = "postflight"
        current, result["primary_after"] = snapshot(peer, expected)
        if current != local:
            raise ValueError("overlay changed")
        result.update(status="passed", phase="complete")
    except (OSError, EOFError, ValueError, TypeError, KeyError, http.client.HTTPException) as error:
        # Do not export exception strings, addresses, device names or raw API replies.
        result["status"] = "blocked" if result["phase"] in ("preflight", "bind") else "failed"
        result["reason"] = type(error).__name__
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("role", choices=("serve", "measure"))
    parser.add_argument("peer", help="paired peer's private Braid IPv4")
    parser.add_argument("--expect", choices=CHANNELS, help="require this primary at both snapshots")
    args = parser.parse_args()
    report = run(args.role, args.peer, args.expect)
    print(json.dumps(report))
    sys.exit({"passed": 0, "failed": 1, "blocked": 2}[report["status"]])
