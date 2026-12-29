"""Contract tests for agent.py. All child processes and results are synthetic."""

import contextlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import agent


class AgentTests(unittest.TestCase):
    def test_continuity_summary_requires_the_complete_workload_and_only_returns_counts(self):
        line = "CONTINUITY_OK samples=30 payload_bytes=16384 max_gap_ms=800 recovery_ms=750"
        self.assertEqual(agent.continuity_result("private-synthetic-value\n" + line + "\n"), {
            "samples": 30, "payload_bytes": 16384, "max_gap_ms": 800, "recovery_ms": 750,
        })
        for invalid in ("", line + "\n" + line, line.replace("30", "10"),
                        line.replace("16384", "64"), line.replace("750", "900"),
                        line + " private-synthetic-value"):
            with self.subTest(invalid=invalid), self.assertRaises(agent.Problem):
                agent.continuity_result(invalid)

    def test_benchmark_runs_in_a_fresh_network_namespace(self):
        with tempfile.TemporaryDirectory() as work, \
                patch.object(agent, "check_lab") as preflight, \
                patch.object(agent, "binary", return_value="/test/braid"), \
                patch.object(os, "readlink", return_value="net:[123]"), \
                patch.object(agent, "run", return_value="") as run:
            for case, option in agent.BENCH.items():
                with self.assertRaises(agent.Problem):
                    agent.execute(case, Path(work), {}, {})
                preflight.assert_called_with(case, {})
                command, env = run.call_args.args
                self.assertEqual(command, ["unshare", "-Urn", "--", "bash", "tests/tun.sh",
                                           "/test/braid", option])
                self.assertEqual(env["BRAID_TEST_OUTER_NETNS"], "net:[123]")

    def test_empty_or_filtered_rust_run_is_not_a_pass(self):
        for out in ("", "test result: ok. 0 passed; 0 failed; 0 ignored; 1 filtered out"):
            with self.assertRaises(agent.Problem):
                agent.rust_result(out, ["expected"])

    def test_child_does_not_inherit_credentials_or_shell_hooks(self):
        sensitive = {"NETBIRD_SETUP_KEY", "BRAID_RELAY_FILE", "TS_AUTHKEY", "PYTHONOPTIMIZE",
                     "HTTPS_PROXY", "BASH_ENV", "INVOCATION_ID"}
        with patch.dict(os.environ, dict.fromkeys(sensitive, "synthetic")):
            self.assertFalse(sensitive.intersection(agent.environment()))

    def test_keep_failure_site_and_omit_private_output(self):
        child = 'print("test route::switch ... FAILED\\ntests/tun.sh:55\\nprivate-synthetic-value"); exit(7)'
        with self.assertRaises(agent.Problem) as raised:
            agent.run([sys.executable, "-c", child], agent.environment(), 5)
        row = raised.exception.result
        self.assertEqual(row["failed_tests"], ["route::switch"])
        self.assertEqual(row["locations"], ["tests/tun.sh:55"])
        self.assertEqual(row["exit_code"], 7)
        self.assertNotIn("private-synthetic-value", json.dumps(row))

    def test_missing_tool_is_blocked(self):
        with self.assertRaises(agent.Problem) as raised:
            agent.run(["missing-ub-fixture"], {"PATH": ""})
        self.assertEqual(raised.exception.result["status"], "blocked")

    def test_unavailable_offline_dependency_is_not_a_product_failure(self):
        child = 'import sys; sys.exit("cannot checkout in the offline mode (--offline)")'
        with self.assertRaises(agent.Problem) as raised:
            agent.run([sys.executable, "-c", child], agent.environment(), 5)
        self.assertEqual(raised.exception.result["status"], "blocked")

    def test_timeout_terminates_lab(self):
        with self.assertRaises(subprocess.TimeoutExpired):
            agent.run([sys.executable, "-c", "import time; time.sleep(30)"], agent.environment(), 0.1)

    def test_report_keeps_running_and_returns_failure_before_blocked(self):
        for first, expected in (({"passed": 1}, 2), (agent.Problem("failed test"), 1)):
            stream = io.StringIO()
            with patch.object(sys, "argv", ["agent.py", "quick", "--json"]), \
                    patch.object(agent, "execute", side_effect=[
                        first, agent.Problem("missing tool", blocked=True), {"passed": 3}
                    ]), contextlib.redirect_stdout(stream):
                self.assertEqual(agent.main(), expected)
            report = json.loads(stream.getvalue())
            self.assertEqual(report["schema"], 1)
            self.assertEqual([row["id"] for row in report["results"]], list(agent.QUICK))
            self.assertEqual(report["results"][-1]["status"], "passed")
            self.assertIn("NetBird Cloud", report["unverified"])


if __name__ == "__main__":
    unittest.main()
