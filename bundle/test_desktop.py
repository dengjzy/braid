"""Run with python3 -B -m unittest bundle.test_desktop."""
import contextlib
import io
import json
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest
from unittest import mock
import zipfile
import zlib

from bundle import dependencies, desktop, notices, release
from mobile.android import notices as android_notices


class DesktopTests(unittest.TestCase):
    def test_download_limits(self):
        with tempfile.TemporaryDirectory() as tmp, contextlib.redirect_stdout(io.StringIO()):
            download = Path(tmp) / "download"
            for _, _, baseline in desktop.TARGETS.values():
                for percent in (105, 110):
                    limit = baseline * percent // 100
                    with download.open("wb") as f:
                        f.truncate(limit)
                        desktop.check_size(download, baseline, percent)
                        f.truncate(limit + 1)
                        with self.assertRaises(SystemExit):
                            desktop.check_size(download, baseline, percent)

    def test_current_panel_required(self):
        page = b"<html>embedded</html>"
        binary = b"\x78\xda" + zlib.compress(page, 9) + b"suffix"
        desktop.verify_panel(binary, page)
        with self.assertRaises(SystemExit):
            desktop.verify_panel(binary, b"stale")

    def test_launchers_remain_executable(self):
        with tempfile.TemporaryDirectory() as tmp:
            for target, launcher in [(desktop.MAC, "Start.command"), (desktop.LINUX, "start.sh")]:
                folder = Path(tmp) / target
                folder.mkdir()
                path = folder / launcher
                path.write_bytes(b"launch")
                path.chmod(0o755)
                archive = desktop.archive_package(folder, target)
                name = f"{target}/{launcher}"
                if target == desktop.MAC:
                    with zipfile.ZipFile(archive) as z:
                        self.assertEqual(z.getinfo(name).date_time, (1980, 1, 1, 0, 0, 0))
                        mode = z.getinfo(name).external_attr >> 16
                        self.assertEqual(z.read(name), b"launch")
                else:
                    with tarfile.open(archive) as tar:
                        for member in tar:
                            self.assertEqual((member.uid, member.gid, member.uname, member.gname,
                                              member.mtime), (0, 0, "", "", 0))
                        mode = tar.getmember(name).mode
                        self.assertEqual(tar.extractfile(name).read(), b"launch")
                self.assertEqual(mode & 0o777, 0o755)

    def test_remap_rust_and_native_keep_flags(self):
        with mock.patch.dict(os.environ, {"RUSTFLAGS": "-Copt-level=s", "CFLAGS": "-O2"}, clear=True):
            env = release.cargo_env(desktop.LINUX)
        flags = env["CARGO_ENCODED_RUSTFLAGS"].split("\x1f")
        self.assertIn("-Copt-level=s", flags)
        self.assertIn(f"--remap-path-prefix={desktop.ROOT}=/braid/src", flags)
        self.assertTrue(env["CFLAGS"].startswith("-O2 "))
        self.assertIn("-ffile-prefix-map=", env["CFLAGS"])
        self.assertIn("-ffile-prefix-map=", env["CXXFLAGS"])

    def test_wintun_rejects_substituted_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            dll, license_file = Path(tmp) / "wintun.dll", Path(tmp) / "LICENSE.txt"
            dll.write_bytes(b"driver")
            license_file.write_bytes(b"terms")
            with self.assertRaises(SystemExit):
                release.verify_wintun(dll, license_file)
            with mock.patch.dict(release.WINTUN, {"bin/wintun.dll": release.sha256(dll)}):
                with self.assertRaises(SystemExit):
                    release.verify_wintun(dll, license_file)

    def test_packaging_rejects_unresolved_notices_before_writing_inventory(self):
        rev = "a" * 40
        for build in ("desktop", "build", "android"):
            with self.subTest(build=build), tempfile.TemporaryDirectory() as tmp:
                folder = Path(tmp)
                responses = ["sample v1.0.0|MIT\n", '{"packages": []}']
                with mock.patch.object(release, "revision", return_value=rev), \
                        mock.patch.object(subprocess, "check_output", side_effect=responses), \
                        self.assertRaisesRegex(SystemExit, "sample 1.0.0"):
                    if build == "android":
                        library = folder / "libbraid_mobile.so"
                        library.write_bytes(b"test library")
                        android_notices.stage(folder, "aarch64-linux-android", library)
                    else:
                        release.stage_materials(folder, desktop.LINUX, "embedded", build, rev)
                self.assertFalse((folder / release.NOTICE_FILE).exists())
                self.assertFalse((folder / "CARGO-DEPENDENCIES.tsv").exists())

    def test_source_manifest_and_package_checks(self):
        rev = "a" * 40
        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(release, "revision", return_value=rev):
            binary, folder = Path(tmp) / "sample", Path(tmp) / "stage"
            binary.write_bytes(b"test binary")
            subprocess.run(["bash", "bundle/stage.sh", binary, folder, "linux", rev],
                           cwd=desktop.ROOT, check=True)
            with self.assertRaisesRegex(SystemExit, "revision changed"):
                release.stage_materials(folder, desktop.LINUX, "embedded", "desktop", "local")
            companion = folder / release.NOTICE_FILE
            companion.write_text("complete notices")
            with mock.patch.object(dependencies, "check", return_value="test inventory") as inventory, \
                    mock.patch.object(notices, "write") as write:
                release.stage_materials(folder, desktop.LINUX, "embedded", "desktop", rev)
                inventory.assert_called_once_with("embedded", desktop.LINUX, False)
                write.assert_called_once_with(companion, "test inventory", "embedded", desktop.LINUX,
                                              False, strict=True)
            self.assertEqual((folder / "CARGO-DEPENDENCIES.tsv").read_text(), "test inventory")
            (folder / "manifest.lock").write_text(f'sha256: "{release.sha256(binary)}"\n')
            source = (folder / "SOURCE.md").read_text()
            self.assertIn(f"/tree/{rev}", source)
            self.assertIn(release.sha256(desktop.ROOT / "Cargo.lock"), source)
            self.assertIn("bundle/desktop.py", source)
            self.assertIn("vendor/easytier", source)
            self.assertIn(f"Braid-source-{rev}.tar.gz", source)
            release.check_package(folder, "linux")
            changes = folder / "EasyTier-CHANGES.md"
            original = changes.read_bytes()
            changes.write_text("not the reviewed notice")
            with self.assertRaisesRegex(SystemExit, "Modified relinking"):
                release.check_package(folder, "linux")
            changes.write_bytes(original)
            companion.unlink()
            with self.assertRaisesRegex(SystemExit, "Missing"):
                release.check_package(folder, "linux")
            companion.write_text("truncated")
            with self.assertRaisesRegex(SystemExit, "does not match SOURCE"):
                release.check_package(folder, "linux")
            companion.write_text("complete notices")
            unexpected = folder / "braid.yaml"
            unexpected.write_bytes(b"private")
            with self.assertRaisesRegex(SystemExit, "Unexpected"):
                release.check_package(folder, "linux")
            unexpected.unlink()
            unexpected.symlink_to(binary)
            with self.assertRaisesRegex(SystemExit, "Unexpected"):
                release.check_package(folder, "linux")
            unexpected.unlink()
            binary = folder / "bin/braid"
            for encoding in ("utf-8", "utf-16-le"):
                binary.write_bytes(str(desktop.ROOT / "build").encode(encoding))
                with self.assertRaisesRegex(SystemExit, "Build-host"):
                    release.check_package(folder, "linux")
            binary.write_bytes(b"wrong executable")
            with self.assertRaisesRegex(SystemExit, "manifest"):
                release.check_package(folder, "linux")
            binary.write_bytes(b"test binary")
            (folder / "licenses/LGPL-3.0.txt").unlink()
            with self.assertRaisesRegex(SystemExit, "Missing"):
                release.check_package(folder, "linux")


class DependencyTests(unittest.TestCase):
    def test_android_check_reviews_mobile_graph_without_native_build(self):
        target = "aarch64-linux-android"
        package = dict(name="braid-mobile", version="1.0.0", license="MIT", source=None,
                       manifest_path=str(desktop.ROOT / "crates/braid-mobile/Cargo.toml"))
        responses = ["braid-mobile v1.0.0|MIT\n", json.dumps({"packages": [package]})]
        with mock.patch.object(subprocess, "check_output", side_effect=responses) as cargo, \
                contextlib.redirect_stdout(io.StringIO()) as output:
            android_notices.main(["--check", target])
        self.assertIn(target, output.getvalue())
        self.assertIn("1 braid-mobile runtime", output.getvalue())
        tree, metadata = (call.args[0] for call in cargo.call_args_list)
        self.assertEqual(tree[tree.index("-p") + 1], "braid-mobile")
        for command, flag in ((tree, "--target"), (metadata, "--filter-platform")):
            self.assertEqual(command[command.index(flag) + 1], target)
            self.assertIn("--locked", command)
            self.assertIn("--offline", command)

    def test_reviewed_overrides_deduplication_and_paths(self):
        packages = [
            f"easytier v2.6.4 ({desktop.ROOT / 'vendor/easytier'})|",
            f"vnt v1.2.16 ({desktop.ROOT / 'vendor/vnt'})|",
            f"packet v0.1.0 ({desktop.ROOT / 'vendor/vnt/packet'})|",
            "webpki v0.22.4|",
            "lib v1.0.0 (https://example.org/project.git#abcdef)|MIT OR Apache-2.0",
            "lib v1.0.0 (https://example.org/project.git#abcdef)|MIT OR Apache-2.0 (*)",
        ]
        result = dependencies.inventory(packages, "embedded", desktop.LINUX)
        self.assertNotIn(str(desktop.ROOT), result)
        self.assertNotIn("https://", result)
        self.assertEqual(result.count("lib\t1.0.0"), 1)
        self.assertIn("webpki\t0.22.4\tISC AND BSD-3-Clause", result)
        self.assertIn("easytier\t2.6.4\tLGPL-3.0-only", result)
        self.assertEqual(result.count("vendor/vnt/LICENSE"), 2)
        with self.assertRaisesRegex(SystemExit, "copyleft"):
            dependencies.inventory(packages, "cloud", desktop.LINUX)

    def test_license_review_required(self):
        for component in ["unknown v1|", "unknown v1|AGPL-3.0-only", "unknown v1|GPL-2.0",
                          "unknown v1|MIT OR LGPL-3.0", "unknown v1|LicenseRef-Proprietary",
                          "easytier v2.6.4 (unrelated)|", "webpki v0.22.5|",
                          "windivert v0.6.1|LGPL-3.0-or-later"]:
            with self.subTest(component=component), self.assertRaises(SystemExit):
                dependencies.inventory([component], "embedded", desktop.WINDOWS)
        for name in ("windivert v0.6.0", "windivert-sys v0.10.0"):
            for target in (desktop.WINDOWS, desktop.LINUX):
                with self.subTest(component=name, target=target), self.assertRaisesRegex(SystemExit, "WinDivert"):
                    dependencies.inventory([name + "|LGPL-3.0-or-later"], "embedded", target)
        with self.assertRaisesRegex(SystemExit, "copyleft"):
            dependencies.inventory(["easytier v2.6.4 (unrelated)|LGPL-3.0-only"], "embedded", desktop.LINUX)

    def test_uses_locked_target_specific_runtime_graph(self):
        with mock.patch.object(subprocess, "check_output", return_value="braid-cli v0.1.0|MIT\n") as cargo:
            dependencies.check("cloud", desktop.LINUX, tiny=True)
        args = cargo.call_args.args[0]
        self.assertIn("--locked", args)
        self.assertIn("--offline", args)
        self.assertEqual(args[args.index("--target") + 1], desktop.LINUX)
        self.assertEqual(args[args.index("--features") + 1], "cloud,small-logs")
        self.assertEqual(args[args.index("--edges") + 1], "normal,no-proc-macro")

    def test_license_texts_are_version_bound_and_missing_materials_flagged(self):
        registry = "registry+https://github.com/rust-lang/crates.io-index"
        with tempfile.TemporaryDirectory() as tmp:
            package = dict(source=registry, manifest_path=str(Path(tmp) / "Cargo.toml"),
                           name="boringtun-easytier", version="0.6.1")
            packages = [package, dict(package, version="0.6.2")]
            lines = [f"{p['name']} v{p['version']}|BSD-3-Clause" for p in packages]
            table = dependencies.inventory(lines, "cloud", desktop.LINUX)
            result = notices.render(table, packages, desktop.LINUX, "cloud")
            self.assertIn("Copyright (c) 2019 Cloudflare", result)
            self.assertIn("MANUAL REVIEW\nboringtun-easytier 0.6.2", result)
            self.assertNotIn(tmp, result)
            (Path(tmp) / "LICENSE").write_text("shared license")
            repeated = notices.render(table, packages, desktop.LINUX, "cloud")
            self.assertEqual(repeated.count("shared license"), 1)
            self.assertNotIn("MANUAL REVIEW", repeated)
