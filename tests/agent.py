#!/usr/bin/env python3
"""Local Braid regression cases. Only stable, non-secret evidence reaches stdout."""

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
QUICK = ("UB-RUNNER", "UB-IP", "UB-UI")
LAB = {
    # Script, required completion marker, minimum occurrences
    "UB-PAIR": ("pair-ipv6.sh", "direct/[fd42::", 2),
    "UB-ROAM": ("rediscovery.sh", "overlay addresses unchanged", 4),
    "UB-RENUMBER": ("renumber.sh", "renumber OK -", 3),
    "UB-STUN": ("roaming.sh", "tcp-relay  3/3 replies", 4),
    "UB-SWITCH": ("tun.sh", "5 received", 4),
    "UB-UPDATE": ("update-tun.sh", "service confirmation and manual rollback OK", 1),
    "UB-ROLLBACK": ("update-tun.sh", "Unreachable peer triggered rollback", 1),
}
SUITES = {"quick": QUICK, "lab": ("UB-PROVIDERS", "UB-DUAL", *LAB)}
SUITES["product"] = ("UB-MEMBERSHIP", "UB-API", "UB-SDK")
SUITES["full"] = (*QUICK, "UB-CORE", "UB-SDK", *SUITES["lab"])
# Keep timing runs separate from routine regression suites.
BENCH = {"UB-CONTINUITY": "--continuity", "UB-CONTINUITY-DELAY": "--continuity-delay"}
SUITES["bench"] = tuple(BENCH)
MEMBERSHIP_CHECKS = [
    "import_requires_independent_owner_trust_and_persists_across_restart",
    "admin_proposal_revokes_live_member_and_owner_closure_propagates",
    "existing_personal_sessions_only_carry_data_after_matching_enrollment",
    "managed_membership_is_revision_checked_and_applied_without_restart",
]
API_CHECKS = [
    "typed_snapshots_and_events_disclose_only_overlay_data",
    "rejects_controls_external_addresses_and_cross_origin_requests",
]
# Optional offline reference implementation. The regular suites never require
# or start an official ZeroTier service.
ZT_CASES = {
    "UB-ZT-INTEROP": ["wake", "cold-port", "native-first", "busy-port", "relay-native-first", "rust-pair"],
    "UB-ZT-ROOT": ["root-only", "standby-only"],
    "UB-ZT-P2P": ["idle-p2p"],
    "UB-ZT-REFRESH": ["renew"],
    "UB-ZT-EXPIRY": ["expire"],
}
SUITES["zt"] = tuple(ZT_CASES)
UNVERIFIED = ["NetBird Cloud", "Tailscale Cloud", "ZeroTier Central",
              "cross-ISP", "native Windows/macOS/mobile"]
DUAL = "direct_and_real_easytier_discover_exchange_and_recover_independently"
# These crates have independent lockfiles and are outside the Cargo workspace.
PROVIDERS = {
    "braid-zt-wire": ["tests::roundtrip_frame"],
    "braid-zt": [
        "policy::tests::short_or_unsigned_config_is_rejected",
        "tests::startup_answers_reverse_challenges_while_awaiting_other_replies",
        "tests::startup_retries_config_via_another_authenticated_root",
        "tests::startup_uses_authenticated_standby_when_primary_whois_is_silent",
        "tests::standby_must_confirm_the_original_controller_identity",
        "tests::root_switch_accepts_a_delayed_controller_reply",
        "tests::root_switch_honors_a_delayed_controller_rejection",
        "port::tests::hint_only_contains_the_last_nonprivileged_port",
        "port::tests::invalid_or_unavailable_hints_are_ignored",
        "tests::retry_reintroduces_client_to_controller_after_unusable_reply",
        "tests::wake_reuses_a_free_port_and_falls_back_if_occupied",
        "tests::silent_planet_clears_the_unreachable_port_hint",
        "transport::tests::direct_expiry_is_not_extended_by_unanswered_maintenance",
        "transport::tests::public_and_lan_challenges_are_independent_and_bounded",
        "transport::tests::udp_peer_errors_back_off_until_a_packet_arrives",
        "transport::tests::udp_socket_failure_still_propagates_after_a_peer_error",
        "transport::tests::quick_replies_do_not_trigger_repeated_gathers",
        "transport::tests::delayed_refresh_is_valid_only_in_the_current_cycle",
        "transport::tests::shutdown_only_reports_safe_controller_failures",
        "fragments::tests::out_of_order_fragments_still_require_whole_packet_authentication",
        "fragments::tests::incomplete_fragments_are_bounded_and_expire",
        "arp::tests::arp_requires_verified_ownership_and_the_correct_group",
        "arp::tests::unicast_arp_and_network_specific_mac",
    ],
    "braid-netbird": ["tests::deny_by_default_and_scope_by_port_and_direction"],
}
NS = ["unshare", "-Urn", "--"]
CARGO_TEST = ["cargo", "test", "--locked", "--offline"]


class Problem(Exception):
    def __init__(self, reason, *, blocked=False, **details):
        self.result = dict(status="blocked" if blocked else "failed", reason=reason, **details)


def environment():
    # Only pass build tools and caches. Never inherit service/profile overrides,
    # cloud credentials, shell hooks, proxies or PYTHONOPTIMIZE.
    allowed = ("PATH", "HOME", "USER", "TMPDIR", "RUSTUP_HOME", "RUSTUP_TOOLCHAIN",
               "CARGO_HOME", "CARGO_TARGET_DIR", "CARGO_BUILD_JOBS", "PNPM_HOME",
               "CC", "CXX", "AR", "PROTOC", "PKG_CONFIG_PATH", "SDKROOT")
    env = {key: os.environ[key] for key in allowed if key in os.environ}
    env.setdefault("CARGO_TARGET_DIR", str(ROOT / "target/agent"))
    env.setdefault("CARGO_BUILD_JOBS", "4")
    env.update(LC_ALL="C", NO_COLOR="1", CARGO_NET_OFFLINE="true",
               CARGO_PROFILE_DEV_DEBUG="0", CARGO_PROFILE_TEST_DEBUG="0", CARGO_INCREMENTAL="0")
    return env


def evidence(output):
    # Do not forward stderr, command arguments, node names, assertions or URLs.
    names = re.findall(r"^test ([A-Za-z0-9_:]+) \.\.\. FAILED$", output, re.M)
    sources = re.findall(r"\b(?:crates/[\w-]+/|(?:webui/)?src/|tests/)[\w./-]+\.(?:rs|tsx?|sh|py)(?::\d+){0,2}", output)
    return dict(failed_tests=names[:12], locations=list(dict.fromkeys(sources))[-10:])


def run(command, env, timeout=1800, *, prerequisite=None):
    with tempfile.TemporaryFile() as log:
        try:
            proc = subprocess.Popen(command, cwd=ROOT, env=env, stdout=log, stderr=log,
                                    stdin=subprocess.DEVNULL, start_new_session=True)
        except (FileNotFoundError, PermissionError):
            raise Problem("missing or unusable tool", blocked=True, tool=Path(command[0]).name)
        try:
            code = proc.wait(timeout)
        finally:
            if proc.poll() is None:  # timeout or Ctrl+C, including nested nodes
                try:
                    if os.name == "posix":
                        os.killpg(proc.pid, signal.SIGKILL)
                    else:
                        proc.kill()
                except ProcessLookupError:
                    pass
                proc.wait()
        log.seek(0)
        output = log.read().decode(errors="replace")
    if code:
        missing = prerequisite is not None or any(s in output for s in (
            "but --offline was specified", "offline mode (--offline)", "in offline mode",
            "Could not find `protoc`", "unshare failed: Operation not permitted",
        ))
        reason = prerequisite or ("build dependency unavailable" if missing else "command failed")
        raise Problem(reason, blocked=missing, exit_code=code, **evidence(output))
    return output


def require(condition, reason):
    if not condition:
        raise Problem(reason)


def rust_result(output, required):
    rows = re.findall(r"^test result: ok\. (\d+) passed; \d+ failed; (\d+) ignored", output, re.M)
    for name in required:
        require(f"test {name} ... ok" in output, f"missing passing test {name}")
    require(rows, "no Rust test summary")
    return {"passed": sum(int(n) for n, _ in rows), "ignored": sum(int(n) for _, n in rows)}


def continuity_result(output):
    # Only release the four counters after a complete run. Never echo child output.
    rows = [line for line in output.splitlines() if line.startswith("CONTINUITY_OK")]
    require(len(rows) == 1, "missing or duplicate continuity summary")
    match = re.fullmatch(
        r"CONTINUITY_OK samples=30 payload_bytes=16384 max_gap_ms=([0-9]{1,5}) recovery_ms=([0-9]{1,5})",
        rows[0],
    )
    require(match, "incomplete continuity run")
    gap, recovery = map(int, match.groups())
    require(0 < recovery <= gap, "invalid continuity measurements")
    return {"samples": 30, "payload_bytes": 16384, "max_gap_ms": gap, "recovery_ms": recovery}


def check_lab(case, env):
    if sys.platform != "linux":
        raise Problem("Linux user and network namespaces required", blocked=True)
    checks = {"user/network namespace or iproute2 unavailable": "ip link set lo up"}
    if case in SUITES["zt"]:
        checks["ZeroTier One reference tools unavailable"] = (
            "command -v zerotier-one && command -v zerotier-cli && command -v zerotier-idtool"
        )
        checks["nested netns, bridge, veth or TAP unavailable"] = (
            "command -v nsenter && unshare -n true && ip link add br0 type bridge && "
            "ip link add ua0 type veth peer name ub0 && ip tuntap add dev check0 mode tap"
        )
    if case == "UB-PAIR":
        checks["dummy link or IPv6 unavailable"] = (
            "ip link add dummy0 type dummy && ip -6 addr add fd42::1/64 dev dummy0 nodad"
        )
    if case == "UB-STUN":
        checks["dummy link or timeout unavailable"] = "command -v timeout && ip link add dummy0 type dummy"
    if case in ("UB-ROAM", "UB-RENUMBER", "UB-SWITCH", "UB-UPDATE", "UB-ROLLBACK", *BENCH):
        checks["nsenter or veth unavailable"] = (
            "command -v nsenter && ip link add name ua0 type veth peer name ub0"
        )
        if case != "UB-ROAM":
            checks["TUN unavailable"] = "ip tuntap add dev check0 mode tun"
    if case in ("UB-RENUMBER", "UB-UPDATE", "UB-ROLLBACK"):
        checks["sha256sum unavailable"] = "command -v sha256sum"
    if case == "UB-RENUMBER":
        checks["ping unavailable"] = "command -v ping"
    if case == "UB-SWITCH":
        checks["ping or iptables unavailable"] = "command -v ping && iptables -S FORWARD"
    if case in BENCH:
        checks["nested namespaces or iptables unavailable"] = (
            "unshare -n true && iptables -S FORWARD"
        )
    if case == "UB-CONTINUITY-DELAY":
        checks["tc netem unavailable"] = (
            "ip link add va0 type veth peer name vb0 && tc qdisc add dev va0 root netem delay 25ms"
        )
    for reason, check in checks.items():
        run([*NS, "bash", "-ec", check], env, 15, prerequisite=reason)


def binary(work, env, rank):
    destination = work / f"braid-{rank}"
    if not destination.exists():
        run(["cargo", "build", "--locked", "--offline", "-p", "braid-cli", "--bin", "braid"],
            dict(env, BRAID_BUILD_RANK=str(rank)))
        shutil.copy2(ROOT / env["CARGO_TARGET_DIR"] / "debug/braid", destination)
    return str(destination)


def execute(case, work, env, result):
    if case == "UB-RUNNER":
        result["phase"] = "reporting"
        out = run([sys.executable, "-B", "tests/test_agent.py"], env, 30)
        count = re.search(r"Ran ([1-9]\d*) tests", out)
        require(count and "OK" in out, "missing runner tests")
        return {"passed": int(count[1])}
    if case == "UB-IP":
        result["phase"] = "init"
        out = run([*CARGO_TEST, "-p", "braid-cli", "--bins", "--test", "overlay"], env)
        return rust_result(out, [
            "init::tests::custom_subnet_is_saved_and_random_addresses_use_the_host_range",
            "init::tests::invalid_subnet_or_host_leaves_no_config_or_identity",
            "custom_subnet_requires_initialization_and_preserves_both_addresses",
        ])
    if case == "UB-UI":
        pnpm = ["pnpm", "--dir", "webui"]
        result["phase"] = "typecheck"
        if not (ROOT / "webui/node_modules/.bin/vite").is_file():
            raise Problem("install locked webui dependencies", blocked=True)
        run([*pnpm, "typecheck"], env)
        result["phase"] = "vitest"
        out = run([*pnpm, "test", "--maxWorkers=3", "--minWorkers=1"], env)
        count = re.search(r"Tests\s+([1-9]\d*) passed", out)
        require(count and "settings.test.tsx" in out, "missing UI tests")
        result["phase"] = "embedded page"
        build = work / "panel"
        run([*pnpm, "build", "--outDir", str(build)], env)
        require((build / "webui_page.html").read_bytes() ==
                (ROOT / "crates/braid-core/src/webui_page.html").read_bytes(),
                "embedded page stale; rebuild with pnpm --dir webui build")
        return {"passed": int(count[1])}
    if case == "UB-SDK":
        result["phase"] = "standalone SDK"
        out = run([*CARGO_TEST, "--manifest-path", "sdk/Cargo.toml", "--all-targets"], env)
        return rust_result(out, ["reads_v1_and_rejects_redirects"])
    if case in ("UB-MEMBERSHIP", "UB-API"):
        result["phase"] = "loopback"
        membership = case == "UB-MEMBERSHIP"
        tests = ["--test", "membership", "--test", "webui_api"] if membership else ["--test", "api_v1"]
        out = run([*CARGO_TEST, "-p", "braid-core", "--features", "embedded", *tests], env)
        return rust_result(out, MEMBERSHIP_CHECKS if membership else API_CHECKS)
    if case == "UB-CORE":
        result["phase"] = "workspace"
        out = run([*CARGO_TEST, "--workspace", "--features", "braid-core/embedded,braid-cli/embedded",
                   "--no-fail-fast"], env)
        return rust_result(out, [
            *MEMBERSHIP_CHECKS, *API_CHECKS,
            "webui::embedded_panel_matches_build_input",
            "config::tests::synced_underlay_preserves_the_first_address_of_each_driver",
            "engine::tests::crowded_peer_preserves_each_enabled_channel_at_the_path_limit",
            "engine::tests::authenticated_probe_can_replace_a_redundant_down_address_at_capacity",
            "engine::tests::restarted_peer_gets_one_sync_on_its_new_path_after_cooldown",
            "engine::tests::zerotier_relay_tracks_authenticated_packets_without_clearing_other_hints",
            "engine::channel::io::tests::confirmed_shutdown_preserves_retry_reason_without_quarantine",
            "peer_sync_keeps_known_ips_and_can_reintroduce_a_locally_removed_peer",
            "disabling_peer_sync_prevents_reintroduction_from_a_stale_hub",
            "zerotier_needs_a_nonzero_inner_port_even_when_other_channels_use_the_same_port",
            "provider_guides_only_offer_the_expected_official_destinations",
            "provider_setup_key_stays_private_and_invalid_network_ids_leave_config_intact",
            "credential_writes_the_secret_and_links_it_from_braid_yaml",
        ])

    result["phase"] = "namespace preflight"
    check_lab(case, env)
    isolated_test = [*NS, "bash", "-ec", 'ip link set lo up; exec "$@"', "lab", *CARGO_TEST]
    if case == "UB-PROVIDERS":
        crates = {}
        for name, expected in PROVIDERS.items():
            result["phase"] = name
            out = run([*isolated_test, "--manifest-path", f"crates/{name}/Cargo.toml", "--lib"], env)
            crates[name] = rust_result(out, expected)
        result["phase"] = "offline provider libraries"
        return {"crates": crates, "passed": sum(c["passed"] for c in crates.values()),
                "ignored": sum(c["ignored"] for c in crates.values())}
    if case in SUITES["zt"]:
        result["phase"] = "build isolated ZeroTier test"
        out = run([*CARGO_TEST, "--manifest-path", "crates/braid-zt/Cargo.toml",
                   "--lib", "--no-run", "--message-format=json"], env)
        artifacts = [json.loads(line) for line in out.splitlines() if line.startswith("{")]
        bins = [a["executable"] for a in artifacts if a.get("executable")
                and a.get("target", {}).get("name") == "braid_zt"]
        require(len(bins) == 1, "missing ZeroTier test executable")
        cases = ZT_CASES[case]
        outside = os.readlink("/proc/self/ns/net")
        for scenario in cases:
            result["phase"] = scenario
            lab = dict(env, HOME=str(work), TMPDIR=str(work))
            out = run([*NS, sys.executable, "-B", "tests/zt_interop.py",
                       outside, bins[0], scenario], lab, timeout=350)
            rust_result(out, ["lab::official_udp"])
            require(f"verified {scenario}" in out, "incomplete ZeroTier lab")
            if scenario == "renew":
                require("reassembled controller packet during startup" in out,
                        "missing fragmented startup response")
                require("signed configuration refreshed reply=true fragmented=true" in out,
                        "missing signed fragmented renewal")
        return {"scenarios": cases, "passed": len(cases)}
    if case == "UB-DUAL":
        result["phase"] = "Direct + EasyTier"
        out = run([*isolated_test, "-p", "braid-core", "--features", "embedded", "--test", "embedded",
                   DUAL, "--", "--ignored", "--exact"], env)
        return rust_result(out, [DUAL])

    if case in BENCH:
        script = "tun.sh"
    else:
        script, marker, count = LAB[case]
    result["phase"] = "build lab nodes"
    old = binary(work, env, 500)
    args = []
    if case == "UB-SWITCH":
        args = [old]
    if case in BENCH:
        args = [old, BENCH[case]]
    if case in ("UB-UPDATE", "UB-ROLLBACK"):
        args = [old, binary(work, env, 501)]
    # These scripts create and verify their own namespaces.
    prefix = [] if script in ("rediscovery.sh", "renumber.sh", "update-tun.sh") else NS
    # Report the failing script and line, never expand or echo the command.
    hook = work / "on-error.sh"
    hook.write_text("""set -E
trap 'printf "%s:%d\\n" "${BASH_SOURCE[0]}" "$LINENO" >&2' ERR
""")
    lab = dict(env, BIN=old, HOME=str(work), TMPDIR=str(work), BASH_ENV=str(hook))
    if case in BENCH:
        lab["BRAID_TEST_OUTER_NETNS"] = os.readlink("/proc/self/ns/net")
    if case == "UB-ROLLBACK":
        lab["BRAID_TEST_FAIL_HEALTH"] = "1"
    result["phase"] = script
    out = run([*prefix, "bash", "tests/" + script, *args], lab, timeout=105 if case in BENCH else 225)
    if case in BENCH:
        return continuity_result(out)
    require(out.count(marker) >= count, "missing lab completion marker")
    return {"checks": out.count(marker)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("suite", nargs="?", default="quick",
                        choices=(*SUITES, *SUITES["full"], *SUITES["zt"], *BENCH, "UB-MEMBERSHIP", "UB-API"))
    parser.add_argument("--json", action="store_true", help="print a single JSON report")
    parser.add_argument("--list", action="store_true", help="list cases without running them")
    args = parser.parse_args()
    if args.list:
        print(json.dumps(SUITES, indent=2))
        return 0
    env = environment()
    results = []
    with tempfile.TemporaryDirectory(prefix="ub-") as work:
        for case in SUITES.get(args.suite, (args.suite,)):
            row = {"id": case, "rerun": f"python3 tests/agent.py {case} --json"}
            start = time.monotonic()
            if not args.json:
                print("Running", case, flush=True)
            try:
                row.update(status="passed", **execute(case, Path(work), env, row))
            except Problem as exc:
                row.update(exc.result)
            except subprocess.TimeoutExpired:
                row.update(status="failed", reason="timeout")
            except OSError as exc:
                row.update(status="blocked", reason=type(exc).__name__, errno=exc.errno)
            row["elapsed_ms"] = round((time.monotonic() - start) * 1000)
            results.append(row)
            if not args.json:
                print(json.dumps(row), flush=True)
    statuses = {row["status"] for row in results}
    status = "failed" if "failed" in statuses else "blocked" if "blocked" in statuses else "passed"
    if args.json:
        print(json.dumps(dict(schema=1, suite=args.suite, status=status, results=results,
                              unverified=UNVERIFIED), indent=2))
    else:
        print(status, "· unverified", ", ".join(UNVERIFIED))
    return {"passed": 0, "failed": 1, "blocked": 2}[status]


if __name__ == "__main__":
    sys.exit(main())
