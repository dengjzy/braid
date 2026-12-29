"""Assemble offline license material for the embedded mobile library."""
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))
from bundle import dependencies, notices, release


def runtime_materials(target):
    """Review the locked mobile graph without requiring a native build or Android SDK."""
    tree = subprocess.check_output([
        "cargo", "tree", "--locked", "--offline", "--target", target, "-p", "braid-mobile",
        "--edges", "normal,no-proc-macro", "--prefix", "none", "--format", "{p}|{l}",
    ], cwd=ROOT, text=True)
    inventory = dependencies.inventory(tree.splitlines(), "embedded", target)
    metadata = subprocess.check_output([
        "cargo", "metadata", "--locked", "--offline", "--format-version", "1",
        "--filter-platform", target,
    ], cwd=ROOT)
    texts = notices.render(inventory, json.loads(metadata)["packages"], target,
                           "braid-mobile", strict=True)
    return inventory, texts


def stage(folder, target, library):
    data = library.read_bytes()
    if any((str(path) + "/").encode() in data for path, _ in release.build_paths()):
        raise SystemExit("Native library contains build paths. Rebuild via mobile/release.rs.")
    inventory, texts = runtime_materials(target)
    for name in ("LICENSE", "THIRD_PARTY_NOTICES.md"):
        shutil.copy(ROOT / name, folder)
    for name, source in release.LICENSE_DIRS.items():
        shutil.copytree(ROOT / source, folder / name)
    (folder / "CARGO-DEPENDENCIES.tsv").write_text(inventory, encoding="utf-8")
    (folder / release.NOTICE_FILE).write_text(texts, encoding="utf-8")
    rev = release.revision()
    source = ("Local preview only. Do not distribute." if rev == "local"
              else f"https://github.com/dengjzy/braid/tree/{rev}")
    (folder / "SOURCE.md").write_text(
        f"# Android build\n\n{source}\n\nTarget {target}. Native SHA-256 {hashlib.sha256(data).hexdigest()}.\n"
        "See docs/MOBILE_RELEASES.md and THIRD_PARTY_NOTICES.md for source and relinking.\n",
        encoding="utf-8")


def main(args):
    if len(args) == 2 and args[0] == "--check":
        inventory, _ = runtime_materials(args[1])
        count = len(inventory.splitlines()) - 1
        print(f"{args[1]}: checked license materials for {count} braid-mobile runtime packages")
    elif len(args) == 3 and args[0] != "--check":
        stage(Path(args[0]), args[1], Path(args[2]))
    else:
        raise SystemExit("Usage: notices.py --check TARGET | notices.py FOLDER TARGET LIBRARY")


if __name__ == "__main__":
    main(sys.argv[1:])
