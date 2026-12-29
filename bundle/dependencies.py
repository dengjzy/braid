"""Check the locked Braid CLI runtime graph and write a path-free license inventory."""
import argparse
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
PROFILES = ("embedded", "easytier", "rust-only", "cloud", "compact", "minimal", "vnt",
            "zerotier", "tailscale", "tailscale-rs", "netbird")
EASYTIER = {"embedded", "easytier", "rust-only"}
# Cargo shows a blank license for crates using license-file or no field.
# Match the exact reviewed version and its source before applying an override.
OVERRIDES = {
    ("easytier", "2.6.4"): ("vendor/easytier", "LGPL-3.0-only", "vendor/easytier/LICENSE"),
    ("vnt", "1.2.16"): ("vendor/vnt", "Apache-2.0", "vendor/vnt/LICENSE"),
    ("packet", "0.1.0"): ("vendor/vnt/packet", "Apache-2.0", "vendor/vnt/LICENSE"),
    ("webpki", "0.22.4"): (None, "ISC AND BSD-3-Clause", "LICENSE and third-party/chromium/LICENSE"),
}
WINDIVERT = {("windivert", "0.6.0"), ("windivert-sys", "0.10.0")}
# Review new license identifiers manually. MPL source availability still applies.
REVIEWED = set("""0BSD Apache-2.0 BSD-2-Clause BSD-3-Clause BSL-1.0 CC0-1.0
CDLA-Permissive-2.0 ISC LLVM-exception MIT MIT-0 MPL-2.0 Unicode-3.0 Unlicense
Zlib AND OR WITH""".split())


def inventory(lines, profile, target):
    rows = set()
    for line in lines:
        # Discard Cargo's local paths, git URLs and duplicate-tree markers.
        match = re.fullmatch(r"([a-zA-Z0-9_-]+) v([0-9a-zA-Z.+-]+)(?: \((.*)\))?\|([^|]*)",
                             line.removesuffix(" (*)"))
        if not match:
            raise SystemExit("Could not parse Cargo tree entry")
        name, version, source, license_id = match.groups()
        key = name, version
        evidence = "Cargo.toml"
        if not license_id and key in OVERRIDES:
            path, license_id, evidence = OVERRIDES[key]
            if source != (str(ROOT / path) if path else None):
                raise SystemExit(f"Unreviewed source for {name} {version}")
        if not license_id:
            raise SystemExit(f"Missing license for {name} {version}")
        if name == "easytier" or key in WINDIVERT or "GPL" in license_id.upper():
            easytier = key == ("easytier", "2.6.4") and license_id == "LGPL-3.0-only"
            driver = key in WINDIVERT and "windows" in target and license_id == "LGPL-3.0-or-later"
            if profile not in EASYTIER or not (easytier or driver):
                raise SystemExit(f"Unexpected copyleft component {name} {version} for {profile}")
        elif not set(re.split(r"[ /()]+", license_id.strip("()"))) <= REVIEWED:
            raise SystemExit(f"Review license for {name} {version}")
        rows.add((name, version, license_id, evidence))
    if not rows:
        raise SystemExit("Empty runtime dependency graph")
    return "package\tversion\tlicense\tevidence\n" + "".join("\t".join(row) + "\n" for row in sorted(rows))


def check(profile, target, tiny=False):
    features = profile + (",small-logs" if tiny else "")
    tree = subprocess.check_output([
        "cargo", "tree", "--locked", "--offline", "--target", target, "-p", "braid-cli",
        "--features", features, "--edges", "normal,no-proc-macro", "--prefix", "none",
        "--format", "{p}|{l}",
    ], cwd=ROOT, text=True, stderr=subprocess.PIPE)
    return inventory(tree.splitlines(), profile, target)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--profile", choices=PROFILES, required=True)
    parser.add_argument("--target", required=True)
    parser.add_argument("--tiny", action="store_true", help="Also enable small-logs")
    parser.add_argument("--output", type=Path)
    parser.add_argument("--notices", type=Path, help="Write separate license and copyright material")
    parser.add_argument("--strict", action="store_true",
                        help="Require complete runtime notice material before publishing")
    args = parser.parse_args(argv)
    try:
        result = check(args.profile, args.target, args.tiny)
        if args.notices or args.strict:
            if __package__:
                from . import notices
            else:
                import notices
            notices.write(args.notices, result, args.profile, args.target, args.tiny, strict=args.strict)
        elif not args.output:
            sys.stdout.write(result)
        if args.output:
            args.output.write_text(result, encoding="utf-8")
    except subprocess.CalledProcessError:
        raise SystemExit("Could not resolve locked Cargo dependencies offline. Check the target cache.") from None
    except (OSError, ValueError, KeyError, TypeError):
        raise SystemExit("Could not read or write runtime notice materials. Check files and metadata.") from None


if __name__ == "__main__":
    main()
