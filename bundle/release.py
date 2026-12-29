"""Shared build, provenance and staging checks for Braid desktop packages."""
import hashlib
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys

if __package__:
    from . import dependencies, notices
else:
    import dependencies, notices

ROOT = Path(__file__).resolve().parents[1]
# SHA-256 of the unmodified files in https://www.wintun.net/builds/wintun-0.14.1.zip
WINTUN = {
    "bin/wintun.dll": "e5da8447dc2c320edc0fc52fa01885c103de8c118481f683643cacc3220dafce",
    "Wintun-LICENSE.txt": "183adac21e7d96c508c8fd34d394b7b6708bc81564ad1bad61ab66143a008cd2",
}
LICENSE_DIRS = {"licenses": "licenses", "web-licenses": "webui/licenses"}
NOTICE_FILE = "THIRD-PARTY-LICENSES.txt"
RELINK_FILES = {"RELINKING.md": "docs/RELINKING.md",
                "EasyTier-CHANGES.md": "vendor/easytier/BRAID-CHANGES.md"}
GUIDES = ("CLOUD", "MEMBERSHIP", "MEMBERSHIP_CLI", "DESKTOP", "API_V1", "DIAGNOSTICS")


def sha256(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def verify_wintun(dll, license_file):
    for file, expected in zip((dll, license_file), WINTUN.values()):
        if not file.is_file() or sha256(file) != expected:
            raise SystemExit("Expected the original Wintun 0.14.1 amd64 DLL and LICENSE.txt")


def build_paths():
    home = Path.home()
    paths = {home: "home", Path(os.getenv("CARGO_HOME", home / ".cargo")): "cargo",
             ROOT: "src", Path(os.getenv("CARGO_TARGET_DIR", ROOT / "target")): "target"}
    # Both rustc and GCC prefer the last matching prefix.
    resolved = {p.resolve(): name for p, name in paths.items()}
    return sorted(((p, name) for p, name in resolved.items() if p.parent != p),
                  key=lambda item: len(str(item[0])))


def cargo_env(target):
    env = os.environ.copy()
    key = "CARGO_TARGET_" + target.upper().replace("-", "_") + "_RUSTFLAGS"
    flags = env.get("CARGO_ENCODED_RUSTFLAGS")
    if flags is None:
        flags = "\x1f".join(env.get("RUSTFLAGS", env.get(key, "")).split())
    maps = [f"{path}=/braid/{name}" for path, name in build_paths()]
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(
        ([flags] if flags else []) + ["--remap-path-prefix=" + m for m in maps])
    env["CC_SHELL_ESCAPED_FLAGS"] = "1"
    for name in ("CFLAGS", "CXXFLAGS"):
        native = shlex.join(["-ffile-prefix-map=" + m for m in maps])
        env[name] = (env.get(name, "") + " " + native).strip()
    return env


def revision():
    def git(*args):
        return subprocess.check_output(["git", *args], cwd=ROOT, stderr=subprocess.DEVNULL).strip()

    try:
        if Path(os.fsdecode(git("rev-parse", "--show-toplevel"))).resolve() != ROOT:
            return "local"
        if not git("status", "--porcelain", "--untracked-files=normal"):
            return git("rev-parse", "--verify", "HEAD").decode("ascii")
    except (OSError, subprocess.CalledProcessError):
        pass
    return "local"


def source_note(rev):
    if rev == "local":
        return "Local preview only. No clean Git revision was available. Do not distribute."
    return (f"[Matching source](https://github.com/dengjzy/braid/tree/{rev})\n\n"
            f"Get `Braid-source-{rev}.tar.gz` alongside this package. "
            "See RELINKING.md for dependencies, library replacement and installation.")


def stage_materials(folder, target, profile, build, rev):
    if revision() != rev:
        raise SystemExit("Source revision changed during packaging. Rebuild from a stable checkout.")
    tiny = build == "build" and os.environ.get("BRAID_TINY") == "1"
    inventory = dependencies.check(profile, target, tiny)
    notices.write(folder / NOTICE_FILE, inventory, profile, target, tiny, strict=True)
    (folder / "CARGO-DEPENDENCIES.tsv").write_text(inventory, encoding="utf-8")
    for name in ("LICENSE", "THIRD_PARTY_NOTICES.md", "docs/CHANNEL_PROFILES.md"):
        shutil.copy(ROOT / name, folder)
    for name, source in LICENSE_DIRS.items():
        shutil.copytree(ROOT / source, folder / name)
    for name, path in RELINK_FILES.items():
        shutil.copy(ROOT / path, folder / name)
    source = source_note(rev)
    if rev == "local":
        print(source, file=sys.stderr)
    rustc = subprocess.check_output(["rustc", "--version"], text=True).strip()
    command = f"BRAID_CHANNELS={profile} bash bundle/build.sh --target {target}"
    if build == "desktop":
        command = f"python3 bundle/desktop.py --target {target}"
        if "windows" in target:
            command += " --wintun /path/to/wintun"
    else:
        for option in ("BRAID_TINY", "BRAID_PACK_RELR"):
            if os.environ.get(option) == "1":
                command = f"{option}=1 {command}"
    (folder / "SOURCE.md").write_text(f"""# Braid desktop source

{source}

- Toolchain `{rustc}`
- Profile `{profile}`
- Cargo.lock SHA-256 `{sha256(ROOT / 'Cargo.lock')}`
- {NOTICE_FILE} SHA-256 `{sha256(folder / NOTICE_FILE)}`

Use the matching checkout and follow docs/BUILD.md and docs/SIZE.md to prepare
the toolchain and locked dependencies. For builds containing EasyTier you can
replace vendor/easytier with a compatible modified copy before rebuilding to
relink Braid. Consult THIRD_PARTY_NOTICES.md and the licenses directory.

```sh
{command}
```

CARGO-DEPENDENCIES.tsv lists Cargo normal dependencies for this target and
feature selection. It excludes build tools, development dependencies and
procedural macros. Review bundled native libraries and WebUI assets separately.
Reproduce the bundled notices from the matching source checkout.

```sh
python3 -B bundle/dependencies.py --profile {profile} --target {target}{" --tiny" if tiny else ""} --strict --notices {NOTICE_FILE}
```
""", encoding="utf-8")


def check_package(folder, platform):
    """Reject unexpected inputs before archiving an existing installation."""
    executable = "bin/braid.exe" if platform == "windows" else "bin/braid"
    launcher = {"windows": "Start.cmd", "macos": "Start.command", "linux": "start.sh"}[platform]
    expected = {executable, launcher, "CARGO-DEPENDENCIES.tsv", "使用说明.txt", "manifest.lock", "SOURCE.md",
                "LICENSE", "THIRD_PARTY_NOTICES.md", NOTICE_FILE, "CHANNEL_PROFILES.md"}
    expected.update(guide + ".md" for guide in GUIDES)
    expected.update(RELINK_FILES)
    for name, source in LICENSE_DIRS.items():
        directory = ROOT / source
        expected.update((Path(name) / p.relative_to(directory)).as_posix()
                        for p in directory.rglob("*") if p.is_file())
    expected.update("licenses/" + name for name in (
        "GPL-3.0.txt", "LGPL-3.0.txt", "Apache-2.0.txt", "MPL-2.0.txt",
        "webpki-0.22.4.txt", "webpki-chromium.txt",
    ))
    if platform == "windows" and (folder / "bin/wintun.dll").exists():
        verify_wintun(folder / "bin/wintun.dll", folder / "Wintun-LICENSE.txt")
        expected.update(WINTUN)
    directories = {str(p) for name in expected for p in Path(name).parents}
    for path in folder.rglob("*"):
        name = path.relative_to(folder).as_posix()
        if path.is_symlink() or (name not in expected and not (path.is_dir() and name in directories)):
            raise SystemExit("Unexpected content in desktop package. Rebuild in a fresh staging directory.")
    prefixes = [(str(path) + "/").encode(encoding) for path, _ in build_paths()
                for encoding in ("utf-8", "utf-16-le")]
    for name in sorted(expected):
        path = folder / name
        if not path.is_file() or not path.stat().st_size:
            raise SystemExit("Missing or empty package file: " + name)
        data = path.read_bytes()
        if any(prefix in data for prefix in prefixes):
            raise SystemExit("Build-host path found in " + name)
        if name in RELINK_FILES and data != (ROOT / RELINK_FILES[name]).read_bytes():
            raise SystemExit("Modified relinking instructions or change notice.")
        if name == NOTICE_FILE:
            checksum = f"{NOTICE_FILE} SHA-256 `{hashlib.sha256(data).hexdigest()}`"
            if checksum not in (folder / "SOURCE.md").read_text(encoding="utf-8"):
                raise SystemExit(f"{NOTICE_FILE} does not match SOURCE.md")
        if name == executable and f'sha256: "{hashlib.sha256(data).hexdigest()}"' not in (folder / "manifest.lock").read_text():
            raise SystemExit("Executable does not match manifest.lock")


if __name__ == "__main__":
    op, *args = sys.argv[1:]
    if op == "revision":
        print(revision())
    elif op == "cargo":
        os.execvpe("cargo", ["cargo", *args[1:]], cargo_env(args[0]))
    elif op == "stage":
        stage_materials(Path(args[0]), *args[1:])
    elif op == "check":
        check_package(Path(args[0]), args[1])
    else:
        raise SystemExit("Unknown release operation")
