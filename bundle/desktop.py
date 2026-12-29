#!/usr/bin/env python3
"""Build and size-check a full desktop download in a fresh output directory."""
import argparse
import hashlib
import json
import lzma
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import zipfile
import zlib

if __package__:
    from . import release, relink
else:
    import release, relink

ROOT = Path(__file__).resolve().parents[1]
LINUX = "x86_64-unknown-linux-gnu"
WINDOWS = "x86_64-pc-windows-gnu"
MAC = "aarch64-apple-darwin"
# Reference archive sizes in bytes, grouped by platform and format.
TARGETS = {
    LINUX: ("linux", "x64", 10655212),
    WINDOWS: ("windows", "x64", 19381094),
    MAC: ("macos", "arm64", 18496518),
}


def verify_panel(binary, page):
    # braid-core/build.rs uses the best zlib compression level. Check the
    # packaged executable itself, even for targets that cannot run here.
    start = 0
    while True:
        start = binary.find(b"\x78\xda", start)
        if start < 0:
            raise SystemExit("Executable does not contain the current embedded WebUI")
        try:
            stream = zlib.decompressobj()
            if stream.decompress(memoryview(binary)[start:start + len(page) + 1024],
                                 len(page) + 1) == page and stream.eof:
                return
        except zlib.error:
            pass
        start += 1


def check_size(archive, baseline, percent):
    size = archive.stat().st_size
    limit = baseline * percent // 100
    print(f"{archive}: {size} bytes ({size / baseline:.2%} of {baseline}, limit {limit})")
    if not 0 < size <= limit:
        raise SystemExit("Desktop archive is empty or exceeds its size budget")


def normalize_member(member):
    member.uid = member.gid = member.mtime = 0
    member.uname = member.gname = ""
    member.pax_headers.clear()
    return member


def archive_package(folder, target):
    if target == LINUX:
        archive = folder.parent / (folder.name + ".tar.xz")
        # Use a single dictionary across the executable and x86 branch filtering.
        filters = [{"id": lzma.FILTER_X86}, {"id": lzma.FILTER_LZMA2, "preset": 9}]
        with lzma.open(archive, "xb", filters=filters) as stream:
            with tarfile.open(mode="w|", fileobj=stream) as tar:
                tar.add(folder, arcname=folder.name, filter=normalize_member)
    else:
        archive = folder.parent / (folder.name + ".zip")
        with zipfile.ZipFile(archive, "x", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
            for path in sorted(folder.rglob("*")):
                if path.is_file():
                    info = zipfile.ZipInfo.from_file(path, path.relative_to(folder.parent))
                    info.date_time = (1980, 1, 1, 0, 0, 0)
                    z.writestr(info, path.read_bytes(), compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)
    return archive


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", choices=TARGETS)
    parser.add_argument("--budget-percent", type=int, default=110)
    parser.add_argument("--wintun", type=Path, help="Extracted Wintun 0.14.1 directory")
    args = parser.parse_args()
    if args.budget_percent <= 0:
        parser.error("budget must be positive")
    host = subprocess.check_output(["rustc", "-vV"], text=True).split("host: ")[1].split()[0]
    target = args.target or host
    if (host, target) not in [(LINUX, LINUX), (LINUX, WINDOWS), (MAC, MAC)]:
        parser.error(f"unsupported build {host} -> {target}")
    platform, arch, baseline = TARGETS[target]
    if target == WINDOWS:
        if not args.wintun or not all((args.wintun / p).is_file() for p in
                                      ("bin/amd64/wintun.dll", "LICENSE.txt")):
            parser.error("Windows requires --wintun with bin/amd64/wintun.dll and LICENSE.txt")
        release.verify_wintun(args.wintun / "bin/amd64/wintun.dll", args.wintun / "LICENSE.txt")
        os.environ.setdefault("CC_x86_64_pc_windows_gnu", "x86_64-w64-mingw32-gcc-posix")
        os.environ.setdefault("CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER",
                              os.environ["CC_x86_64_pc_windows_gnu"])
    cache = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target/ub-pack")).resolve()
    os.environ.update(CARGO_TARGET_DIR=str(cache), CARGO_PROFILE_RELEASE_STRIP="symbols",
                      CARGO_PROFILE_RELEASE_OPT_LEVEL="z" if target == WINDOWS else "s")
    os.environ.setdefault("CARGO_BUILD_JOBS", "4")
    rev = release.revision()
    common = ["--locked", "--offline"]
    metadata = subprocess.check_output(["cargo", "metadata", *common, "--no-deps",
                                        "--format-version", "1"], cwd=ROOT)
    version, = (p["version"] for p in json.loads(metadata)["packages"] if p["name"] == "braid-cli")
    cross = ["--target", target] if target != host else []
    subprocess.run(["cargo", "build", *common, "--release", "-p", "braid-cli",
                    "--features", "embedded", "--bin", "braid", *cross], cwd=ROOT,
                   env=release.cargo_env(target), check=True)
    exe = "braid.exe" if target == WINDOWS else "braid"
    artifact = (cache / target if cross else cache) / "release" / exe
    out = Path(tempfile.mkdtemp(prefix="desktop-", dir=cache))
    folder = out / f"Braid-{version}-{platform}-{arch}"
    subprocess.run(["bash", "bundle/stage.sh", artifact, folder, platform, rev], cwd=ROOT, check=True)
    binary = folder / "bin" / exe
    if target == MAC:
        subprocess.run(["codesign", "--force", "--sign", "-", binary], check=True)
        subprocess.run(["codesign", "--verify", binary], check=True)
    elif target == WINDOWS:
        shutil.copyfile(args.wintun / "bin/amd64/wintun.dll", folder / "bin/wintun.dll")
        shutil.copyfile(args.wintun / "LICENSE.txt", folder / "Wintun-LICENSE.txt")
    release.stage_materials(folder, target, "embedded", "desktop", rev)
    manifest = (ROOT / "bundle/manifest.yaml").read_text()
    if target == MAC:
        manifest = manifest.replace("arch: amd64", "arch: arm64").replace("__OS__-x86_64", "darwin-arm64")
    payload = binary.read_bytes()
    size = len(payload)
    fields = dict(VERSION=version, OS=platform, TARGET=target, EXE=exe, SIZE=str(size),
                  SHA256=hashlib.sha256(payload).hexdigest())
    for key, value in fields.items():
        manifest = manifest.replace(f"__{key}__", value)
    (folder / "manifest.lock").write_text(manifest + "channel_profile: embedded\n")
    print(f"{binary}: {size} bytes", flush=True)
    release.check_package(folder, platform)
    companion = out / release.NOTICE_FILE
    shutil.copyfile(folder / release.NOTICE_FILE, companion)
    archive = archive_package(folder, target)
    artifacts = [archive, companion]
    if rev != "local":
        artifacts.append(relink.export(out, rev))
    (out / "SHA256SUMS").write_text("".join(
        f"{release.sha256(path)}  {path.name}\n" for path in artifacts))
    check_size(archive, baseline, args.budget_percent)
    # A UI rebuild may finish while the archive is being compressed.
    verify_panel(payload, (ROOT / "crates/braid-core/src/webui_page.html").read_bytes())


if __name__ == "__main__":
    main()
