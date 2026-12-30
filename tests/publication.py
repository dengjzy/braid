"""Inspect staged content or the actual objects to publish. Never print file contents or identities."""
import argparse
import hashlib
import os
from pathlib import Path, PurePosixPath
import re
import subprocess
import sys
import tomllib

import webui_licenses

ROOT = Path(__file__).resolve().parents[1]
GIT = ["git", "--no-replace-objects"]
MIT_SHA256 = "5a55ffa933143ae7abf68aee7a62e1fa0b6c575a0f19ad19929a4ea2557d1dce"
PRIVATE_NAMES = {"braid.yaml", "identity.secret", "udp.port", ".env"}
PRIVATE_SUFFIXES = (".relay.json", ".key", ".p12", ".pfx", ".jks", ".keystore",
                    ".pcap", ".pcapng", ".keylog", ".pem", ".dmp", ".mobileprovision", ".jsonl")
SENSITIVE = re.compile(
    rb"-----BEGIN (?:OPENSSH |RSA |EC |ENCRYPTED )?PRIVATE KEY-----\s+[A-Za-z0-9+/]{24}"
    rb"|braid[1-5]:ey[A-Za-z0-9_-]{40,}|tskey-(?:auth|net|client|api)-[A-Za-z0-9-]{24,}"
    rb"|github_pat_[A-Za-z0-9_]{45,}|gh[pousr]_[A-Za-z0-9]{32,}"
)
# Match old Braid release prose without banning versioned CLI examples or dependencies.
RETIRED_RELEASE = re.compile(
    r"(?<![\w.])(?:Braid\s+|(?:已发布的|稳定版)\s*|^#{1,6}\s+)v?0\.1\.0(?![\w-]|\.\d)"
    r"|(?<![\w.])v0\.1\.0\s*(?:downloads?\b|release\b|archive\b|/\s*developer preview|下载|安装包|已下架|发布)",
    re.IGNORECASE | re.MULTILINE,
)
NOREPLY = re.compile(rb"(?:[^@<>\s]+@users\.noreply\.github\.com|noreply@github\.com)", re.I)
TRAILER = re.compile(rb"^(?:co-authored-by|signed-off-by|reviewed-by|acked-by|tested-by):", re.I)


def git(*args):
    return subprocess.check_output([*GIT, *args], cwd=ROOT, stderr=subprocess.PIPE)


def private_identity(line):
    address = re.search(rb"<([^<>]*)>\s*(?:\d+ [+-]\d{4})?$", line)
    return bool(address and NOREPLY.fullmatch(address[1]))


def path_issue(name):
    path = PurePosixPath(name.lower())
    if (path.name in PRIVATE_NAMES or path.name.endswith(PRIVATE_SUFFIXES)
            or path.match(".udp.port.*.tmp")
            or path.match("braid-diagnostics*.json") or "secrets" in path.parts
            or path.parts[0] == "private"
            or (path.name.startswith(".env.") and path.name != ".env.example")):
        return "local configuration or capture"
    if path.suffix in (".dll", ".lib", ".sys", ".exe", ".so", ".dylib", ".apk", ".aab"):
        return "unreviewed binary"


def checks(name, data):
    problem = path_issue(name)
    if problem:
        yield problem
    if SENSITIVE.search(data):
        yield "possible credential or invitation"
    if PurePosixPath(name).name == "Cargo.toml" and not name.startswith("vendor/"):
        try:
            manifest = tomllib.loads(data.decode())
            package = manifest.get("package", manifest.get("workspace", {}).get("package", {}))
            if package.get("license") not in ("MIT", {"workspace": True}):
                yield "unexpected project license"
        except (ValueError, AttributeError):
            yield "invalid project manifest"
    if name.endswith((".md", ".html")):
        if b"releases/download/v0.1.0/" in data:
            yield "withdrawn download URL"
        if not name.startswith(("vendor/", "licenses/")) and RETIRED_RELEASE.search(data.decode(errors="replace")):
            yield "obsolete Braid release reference"


def objects(ids):
    with subprocess.Popen([*GIT, "cat-file", "--batch"], cwd=ROOT,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as batch:
        for oid in ids:
            batch.stdin.write(oid + b"\n")
            batch.stdin.flush()
            fields = batch.stdout.readline().split()
            if len(fields) != 3 or fields[0] != oid:
                raise SystemExit("Unable to read Git object.")
            data = batch.stdout.read(int(fields[2]))
            if batch.stdout.read(1) != b"\n":
                raise SystemExit("Incomplete Git object.")
            yield oid, fields[1], data
        batch.stdin.close()
        if batch.wait():
            raise SystemExit("git cat-file failed")


def snapshot(revision=None):
    """Check the index at commit time and each pushed tree at push time."""
    paths = (git("ls-tree", "-r", "-z", revision + "^{tree}") if revision
             else git("ls-files", "-s", "-z"))
    files = {}
    for row in paths.split(b"\0"):
        if not row:
            continue
        meta, name = row.split(b"\t", 1)
        mode, second, third = meta.split()
        if ((second != b"blob" if revision else third != b"0")
                or mode not in (b"100644", b"100755", b"120000")):
            raise SystemExit("Resolve index conflicts and review submodules before publishing.")
        files[os.fsdecode(name)] = third if revision else second
    reviewed = {}
    for name, (_, kind, data) in zip(files, objects(files.values()), strict=True):
        if kind != b"blob":
            raise SystemExit("Unexpected file object type.")
        yield from ((name, issue) for issue in checks(name, data))
        if name == "LICENSE" or name.startswith("webui/"):
            reviewed[name] = data
    for hook in (".githooks/pre-commit", ".githooks/pre-push"):
        if hook not in files:
            yield hook, "missing publication hook"
    for name, mirror in [("SKILL.md", "site/SKILL.md"), ("docs/START.md", "site/START.md")]:
        if name not in files or files[name] != files.get(mirror):
            yield mirror, "out of sync"
    if hashlib.sha256(reviewed.get("LICENSE", b"")).hexdigest() != MIT_SHA256:
        yield "LICENSE", "review changes to the project's MIT license"
    yield from webui_licenses.check(reviewed)


def history(revisions):
    """Scan even files removed in later commits. Apply current package rules only to tips."""
    if git("rev-parse", "--is-shallow-repository").strip() != b"false":
        raise SystemExit("Fetch full history before checking publication.")
    # The public repository started with reviewed hooks. Reject imports from
    # unrelated roots even if the final checkout contains only approved files.
    roots = git("rev-list", "--max-parents=0", *revisions, "--").splitlines()
    if len(roots) != 1 or not git("ls-tree", roots[0], "--", ".githooks/pre-push"):
        yield "history", "unexpected root commit, port changes onto the public main branch"
    paths = git("log", "--root", "--no-renames", "-m", "--format=", "--name-only",
                "-z", "--diff-filter=AMT", *revisions, "--")
    for name in set(paths.split(b"\0")) - {b""}:
        problem = path_issue(os.fsdecode(name))
        if problem:
            yield "history", problem
    ids = git("rev-list", "--objects", "--no-object-names", *revisions, "--").splitlines()
    for oid, kind, data in objects(ids):
        if kind == b"tree":
            continue
        label = oid[:12].decode("ascii")
        if SENSITIVE.search(data):
            yield label, "possible credential or invitation in history"
        if kind in (b"commit", b"tag"):
            header, _, body = data.partition(b"\n\n")
            required = [b"author ", b"committer "] if kind == b"commit" else [b"tagger "]
            for field in required:
                lines = [line for line in header.splitlines() if line.startswith(field)]
                if len(lines) != 1 or not private_identity(lines[0]):
                    yield label, "use a GitHub noreply email for " + field.decode().strip()
            if any(TRAILER.match(line) and not private_identity(line) for line in body.splitlines()):
                yield label, "review attribution email in message"


def push_targets(lines):
    for line in lines:
        _, oid, dest, _ = line.split()
        if not re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", oid):
            raise SystemExit("Invalid push object.")
        if not int(oid, 16):
            continue
        if not dest.startswith(("refs/heads/", "refs/tags/")):
            raise SystemExit("Only branches and tags may be published.")
        yield oid


def inspect(args):
    if args.pre_push:
        tips = sorted(set(push_targets(sys.stdin)))
        for oid in tips:
            yield from snapshot(oid)
        if tips:
            yield from history(tips)
        return
    if args.pre_commit:
        for role in ("GIT_AUTHOR_IDENT", "GIT_COMMITTER_IDENT"):
            if not private_identity(git("var", role).strip()):
                yield role, "use a GitHub noreply address in this repository"
    yield from snapshot()
    if args.history:
        tag = os.environ.get("GITHUB_REF", "")
        yield from history(["HEAD", tag] if tag.startswith("refs/tags/") else ["HEAD"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    for name in ("pre-commit", "pre-push", "history"):
        mode.add_argument("--" + name, action="store_true")
    try:
        violations = sorted(set(inspect(parser.parse_args())))
    except subprocess.CalledProcessError:
        raise SystemExit("Cannot read Git metadata. Check the checkout and local identity.") from None
    for name, problem in violations:
        print(f"{name!r} — {problem}", file=sys.stderr)
    print(f"Publication check found {len(violations)} issues.")
    return bool(violations)


if __name__ == "__main__":
    sys.exit(main())
