"""Collect local license texts for an already checked Cargo runtime inventory."""
from pathlib import Path
import hashlib
import json
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
DOCUMENT = re.compile(r"^(?:licen[cs]e|copying|copyright|notice)s?(?:$|[._-])", re.I)
PACKAGE = re.compile(r"[A-Za-z0-9_-]+ [0-9][A-Za-z0-9.+-]*")


def source_name(package):
    name, version, source = package["name"], package["version"], package["source"]
    if source in ("registry+https://github.com/rust-lang/crates.io-index", "sparse+https://index.crates.io/"):
        return f"https://crates.io/crates/{name}/{version}"
    if source and source.startswith("git+"):
        remote, _, commit = source[4:].partition("#")
        remote = remote.partition("?")[0]
        if re.fullmatch(r"https://github\.com/[\w.-]+/[\w.-]+", remote) and re.fullmatch(r"[a-f0-9]{40}", commit):
            return remote.removesuffix(".git") + "/tree/" + commit
    if not source:
        path = Path(package["manifest_path"]).parent
        if path.is_relative_to(ROOT):
            return path.relative_to(ROOT).as_posix()
    return "See Cargo.lock"


def documents(package, tailscale):
    directory = Path(package["manifest_path"]).parent
    source = source_name(package)
    if source.startswith("crates/braid-"):
        return [("Braid/LICENSE", ROOT / "LICENSE")]
    docs = []
    if source == "vendor/vnt/packet":
        docs.append(("vendor/vnt/LICENSE", ROOT / "vendor/vnt/LICENSE"))
    if (package["source"] or "").startswith("git+") and (directory.parent / ".git").is_dir():
        docs.extend(("repository/" + f.name, f) for f in sorted(directory.parent.glob("LICENSE*")) if f.is_file())
    for file in sorted(directory.rglob("*")):
        if not DOCUMENT.match(file.name) and file.parent.name.upper() != "LICENSES":
            continue
        relative = file.relative_to(directory)
        if "target" in relative.parts or not file.is_file():
            continue
        if file.is_symlink() and file.resolve() != ROOT / "vendor/LICENSE":
            continue
        docs.append((relative.as_posix(), file))
    if (not docs and package["name"].startswith("ts_") and tailscale
            and package["version"] == tailscale["version"] and package["license"] == "BSD-3-Clause"
            and package["repository"] == tailscale["repository"] == "https://github.com/tailscale/tailscale-rs"):
        docs.append(("tailscale/LICENSE", Path(tailscale["manifest_path"]).parent / "LICENSE"))
    return docs


def supplements():
    root = ROOT / "licenses"
    records = json.loads((root / "upstream/sources.json").read_text(encoding="utf-8"))
    if not isinstance(records, dict):
        raise SystemExit("Invalid supplemental license index")
    result = {}
    for key, sources in records.items():
        if not PACKAGE.fullmatch(key) or not isinstance(sources, list) or not sources:
            raise SystemExit("Invalid supplemental license record")
        for item in sources:
            path = root / item["file"]
            if not path.resolve().is_relative_to(root) or not path.is_file():
                raise SystemExit("Missing supplemental license for " + key)
            if hashlib.sha256(path.read_bytes()).hexdigest() != item["sha256"]:
                raise SystemExit("Supplemental license checksum mismatch for " + key)
            result.setdefault(key, []).append((item["source"], path))
    return result


def render(inventory, packages, target, features, *, strict=False):
    """Preview unresolved materials by default. Fail before writing in strict mode."""
    extra = supplements()
    by_version = {}
    for p in packages:
        by_version.setdefault((p["name"], p["version"]), []).append(p)
    texts, entries, manual = {}, [], set()
    errors = []
    for row in inventory.splitlines()[1:]:
        name, version, license_id, evidence = row.split("\t")
        key = f"{name} {version}"
        if not PACKAGE.fullmatch(key):
            raise SystemExit("Invalid package identifier in runtime inventory")
        matches = by_version.get((name, version), [])
        refs = []
        issue = "missing or ambiguous Cargo metadata"
        if len(matches) == 1:
            package = matches[0]
            refs.append(source_name(package))
            supplemental = extra.get(key, []) if refs[0].startswith("https://crates.io/crates/") else []
            if strict and evidence == "Cargo.toml" and package.get("license") != license_id:
                errors.append(f"{key} — license declaration differs from Cargo metadata")
            shared = by_version.get(("tailscale", version), [])
            docs = documents(package, shared[0] if len(shared) == 1 else None)
            if strict:
                directory = Path(package["manifest_path"]).parent
                required = []
                if package.get("license_file"):
                    required.append(directory / package["license_file"])
                if evidence != "Cargo.toml":
                    # Reviewed overrides may cite more than one file, e.g. webpki.
                    base = ROOT if evidence.startswith("vendor/") else directory
                    required.extend(base / part for part in evidence.split(" and "))
                if required:
                    collected = {path.resolve() for _, path in docs}
                    if any(path.resolve() not in collected for path in required):
                        errors.append(f"{key} — missing declared license file")
                elif docs and not supplemental and not any(
                    re.search(r"licen[cs]e|copying", label, re.I) for label, _ in docs
                ):
                    errors.append(f"{key} — attribution found without a license file")
            # Keep the crate's own attributions alongside reviewed supplements.
            docs.extend(supplemental)
            issue = "unreadable notice material" if docs else "missing notice material"
            for label, file in docs:
                try:
                    content = file.read_text(encoding="utf-8-sig").strip()
                except (OSError, UnicodeError):
                    content = ""
                if not content or "\x00" in content:
                    manual.add(key)
                    continue
                ref = texts.setdefault(content, len(texts) + 1)
                refs.append(f"[{ref}] {label}")
        if len(refs) < 2 or key in manual:
            refs.append("MANUAL REVIEW required for missing or unreadable materials")
            manual.add(key)
            if strict:
                errors.append(f"{key} — {issue}")
        entries.append(f"{key}  {license_id}\n  " + "\n  ".join(refs))
    if strict and not entries:
        raise SystemExit("Empty runtime dependency graph")
    if errors:
        raise SystemExit("\n".join(errors))
    pending = sorted(manual)
    header = (f"Braid Cargo runtime notices for {target} ({features})\n"
              "Identical texts share an index. Check applicable attribution and source obligations\n"
              "before release. See THIRD_PARTY_NOTICES.md for native and WebUI components.\n"
              f"{len(entries)} packages, {len(texts)} distinct texts, {len(pending)} requiring manual review.\n")
    if pending:
        header += "\nMANUAL REVIEW\n" + "\n".join(pending) + "\n"
    body = "\n\n".join(f"[{index}]\n{text}" for text, index in texts.items())
    return header + "\nPACKAGES\n\n" + "\n\n".join(entries) + "\n\nTEXTS\n\n" + body + "\n"


def write(output, inventory, profile, target, tiny=False, *, strict=False):
    features = profile + (",small-logs" if tiny else "")
    # The metadata query may also include other workspace members. Restrict the
    # output to the exact runtime tree supplied by the caller.
    metadata = subprocess.check_output([
        "cargo", "metadata", "--locked", "--offline", "--format-version", "1",
        "--filter-platform", target, "--features", "braid-cli/" + features,
    ], cwd=ROOT, stderr=subprocess.PIPE)
    result = render(inventory, json.loads(metadata)["packages"], target, features, strict=strict)
    if any(str(path) + "/" in result for path in (ROOT, Path.home())):
        raise SystemExit("Build-host path found in third-party license material")
    if output:
        output.write_text(result, encoding="utf-8")
    print(result.splitlines()[3], file=sys.stderr)
