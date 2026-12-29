#!/usr/bin/env python3
"""Export the exact tracked Braid source and optionally relink against a modified EasyTier."""
import argparse
import hashlib
import os
from pathlib import Path
import re
import secrets
import subprocess
import tarfile
import tempfile

if __package__:
    from . import release
else:
    import release

ROOT = Path(__file__).resolve().parents[1]
REQUIRED = {
    "LICENSE", "THIRD_PARTY_NOTICES.md", "licenses/GPL-3.0.txt", "licenses/LGPL-3.0.txt",
    "Cargo.toml", "Cargo.lock", "docs/RELINKING.md", "bundle/desktop.py", "bundle/relink.py",
    "crates/braid-cli/src/main.rs", "crates/braid-core/src/webui_page.html",
    "webui/package.json", "webui/pnpm-lock.yaml", "vendor/LICENSE", "vendor/easytier/LICENSE",
    "vendor/easytier/BRAID-CHANGES.md", "vendor/easytier/src/lib.rs",
    "vendor/easytier-rpc-build/src/lib.rs", "vendor/easytier-rpc-build/LICENSE",
}


def stem(rev):
    if not re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", rev):
        raise SystemExit("A clean Git revision is required for a source archive.")
    return "Braid-source-" + rev


def check_archive(path, rev):
    """Compare every archived file, symlink and executable bit with the committed tree."""
    prefix = stem(rev) + "/"
    entries = subprocess.check_output(["git", "ls-tree", "-r", "-z", rev], cwd=ROOT)
    expected = {}
    for record in entries.rstrip(b"\0").split(b"\0"):
        meta, name = record.split(b"\t", 1)
        mode, kind, oid = meta.decode("ascii").split()
        if kind != "blob" or mode not in ("100644", "100755", "120000"):
            raise SystemExit("Review non-file source entries before distributing.")
        expected[os.fsdecode(name)] = mode, oid
    if REQUIRED - expected.keys():
        raise SystemExit("Missing required source, license or build instructions.")
    with tarfile.open(path, "r:gz") as archive:
        if archive.pax_headers.get("comment") != rev:
            raise SystemExit("Source archive revision mismatch.")
        for item in archive:
            if item.isdir():
                continue
            name = item.name.removeprefix(prefix)
            if not item.name.startswith(prefix) or name not in expected:
                raise SystemExit("Unexpected or duplicate source archive entry.")
            mode, oid = expected.pop(name)
            if item.issym() and mode == "120000":
                data = os.fsencode(item.linkname)
            elif item.isfile() and mode == ("100755" if item.mode & 0o111 else "100644"):
                data = archive.extractfile(item).read()
            else:
                raise SystemExit("Source archive type or mode mismatch.")
            blob = hashlib.new("sha1" if len(oid) == 40 else "sha256")
            blob.update(f"blob {len(data)}\0".encode("ascii"))
            blob.update(data)
            if blob.hexdigest() != oid:
                raise SystemExit("Source archive content differs from Git.")
    if expected:
        raise SystemExit("Incomplete source archive.")


def export(folder, rev):
    name = stem(rev)
    if release.revision() != rev:
        raise SystemExit("Source revision changed before export.")
    folder.mkdir(parents=True, exist_ok=True)
    path = folder / (name + ".tar.gz")
    with tempfile.TemporaryDirectory(dir=folder) as tmp:
        candidate = Path(tmp) / path.name
        subprocess.run(["git", "archive", "--format=tar.gz", "--prefix=" + name + "/",
                        "--output", str(candidate.resolve()), rev], cwd=ROOT, check=True)
        check_archive(candidate, rev)
        if path.exists() or path.is_symlink():
            if path.is_symlink() or not path.is_file() or release.sha256(candidate) != release.sha256(path):
                raise SystemExit("Source archive already exists with different contents.")
        else:
            candidate.rename(path)
    return path


def modify_library(root, marker):
    constants = root / "vendor/easytier/src/common/constants.rs"
    modified, count = re.subn(
        r"pub const EASYTIER_VERSION: &str = git_version::git_version!\([^;]*?\);",
        f'pub const EASYTIER_VERSION: &str = "{marker}";',
        constants.read_text(encoding="utf-8"),
    )
    if count != 1:
        raise SystemExit("Review the EasyTier version probe for this revision.")
    constants.write_text(modified, encoding="utf-8")


def verify(path, rev):
    # Only invoked on a checked archive we just made, never on an arbitrary download.
    with tempfile.TemporaryDirectory(prefix="braid-relink-") as tmp:
        root = Path(tmp) / stem(rev)
        with tarfile.open(path, "r:gz") as archive:
            archive.extractall(tmp, filter="data")
        marker = "braid-relink-" + secrets.token_hex(12)
        modify_library(root, marker)
        env = dict(os.environ, CARGO_NET_OFFLINE="true", CARGO_INCREMENTAL="0",
                   CARGO_PROFILE_DEV_DEBUG="0", CARGO_TARGET_DIR=str(Path(tmp) / "target"))
        env.setdefault("CARGO_BUILD_JOBS", "4")
        subprocess.run(["cargo", "build", "--locked", "--offline", "-p", "braid-cli",
                        "--features", "embedded", "--bin", "braid"], cwd=root, env=env, check=True)
        binary = Path(env["CARGO_TARGET_DIR"]) / "debug" / ("braid.exe" if os.name == "nt" else "braid")
        if marker.encode() not in binary.read_bytes():
            raise SystemExit("Modified EasyTier marker missing in the rebuilt executable.")
        print("Verified modified EasyTier in a fresh offline embedded host build. The rebuilt Braid program was not launched.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--verify", action="store_true", help="Build an isolated modified host copy offline")
    args = parser.parse_args()
    rev = release.revision()
    path = export(args.output, rev)
    if args.verify:
        verify(path, rev)
    print(f"{release.sha256(path)}  {path.name}")


if __name__ == "__main__":
    main()
