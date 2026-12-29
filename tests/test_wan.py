"""Offline checks only. No running Braid node or network account required."""
from concurrent.futures import ThreadPoolExecutor
import json
import socket
import unittest
from unittest.mock import patch

import wan


class WanTests(unittest.TestCase):
    def test_rejects_unpaired_local_and_non_overlay_before_opening_tcp(self):
        data = {"status": {"overlay_ip": "10.173.0.1"}, "devices": []}
        with patch.object(wan, "api", side_effect=data.__getitem__), patch("socket.socket") as tcp:
            for peer in ("10.173.0.1", "10.173.0.2", "0.0.0.0", "localhost",
                         "127.0.0.1", "::", "203.0.113.6", "224.0.0.1"):
                result = wan.run("serve", peer)
                self.assertEqual(result["status"], "blocked")
                self.assertNotIn(peer, json.dumps(result))
            tcp.assert_not_called()

    def test_channel_guard_and_redaction(self):
        peer = "10.173.0.2"
        path = {"primary": True, "state": "up", "channel": "netbird"}
        data = {"status": {"overlay_ip": "10.173.0.1"},
                "devices": [{"overlay_ip": peer, "paths": [path]}]}
        with patch.object(wan, "api", side_effect=data.__getitem__), patch("socket.socket") as tcp:
            self.assertEqual(wan.snapshot(peer, "netbird"), ("10.173.0.1", "netbird"))
            self.assertEqual(wan.run("measure", peer, "direct")["status"], "blocked")
            path["channel"] = "private-value"
            report = wan.run("measure", peer)
            self.assertEqual(report["status"], "blocked")
            self.assertNotIn("private-value", json.dumps(report))
            tcp.assert_not_called()

    def test_one_stream(self):
        left, right = socket.socketpair()
        a, b = {}, {}
        with left, right, ThreadPoolExecutor(1) as pool, patch.object(wan, "INTERVAL", 0):
            server = pool.submit(wan.transfer, left, False, a)
            wan.transfer(right, True, b)
            server.result(timeout=2)
        self.assertEqual(a, {"samples": wan.SAMPLES})
        self.assertEqual(b["samples"], wan.SAMPLES)
        self.assertGreaterEqual(b["p95_echo_ms"], b["p50_echo_ms"])
        self.assertGreaterEqual(b["max_gap_ms"], 0)

    def test_rejects_corruption_and_disconnect(self):
        for payload, error in [(b"x" * wan.PAYLOAD, ValueError), (b"x", EOFError)]:
            left, right = socket.socketpair()
            with left, right:
                right.sendall(payload)
                right.shutdown(socket.SHUT_WR)
                with self.assertRaises(error):
                    wan.transfer(left, False, {})


if __name__ == "__main__":
    unittest.main()
